//! The app's one [`Node`]: started at launch, restarted when its transport settings change,
//! shut down on quit, and its changes passed on to the UI as `state-changed` while the panel
//! shows, as notifications when friends share ports or knock, and to the tray.

use std::path::PathBuf;
use std::sync::{Mutex as StdMutex, OnceLock, PoisonError};
use std::time::Duration;

use coop_core::store::Store;
use coop_core::{Node, NodeConfig};
use tauri::async_runtime::{self, JoinHandle};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_autostart::ManagerExt;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Mutex, Notify, watch};

use crate::dto::{self, AppState};
use crate::{announce, tray};

/// Overrides the data dir, so several instances can run side by side on one machine.
pub const DATA_DIR_ENV: &str = "COOP_DATA_DIR";
/// Carries the new [`AppState`], or `null` when the node stopped and could not start again.
pub const STATE_CHANGED: &str = "state-changed";
/// The panel was shown: the UI refreshes what it fetched itself (the project list).
pub const PANEL_SHOWN: &str = "panel-shown";
/// How often live telemetry the node sends no event for (path RTT, invites expiring) is
/// checked for changes while the panel shows.
const LIVE_INTERVAL: Duration = Duration::from_secs(1);

pub struct Backend {
    data_dir: Option<PathBuf>,
    /// Opened by the first node and shared by every node after it, so nothing a node shutting
    /// down still writes is lost.
    store: OnceLock<Store>,
    running: Mutex<Option<Running>>,
    /// Whether the panel shows; nothing is sent to the UI while it doesn't.
    panel: watch::Sender<bool>,
    /// Start at login, read once: only this app changes it.
    start_at_login: StdMutex<Option<bool>>,
    /// Something `get_state` returns changed that the node sends no event for.
    changed: Notify,
}

struct Running {
    node: Node,
    notifier: JoinHandle<()>,
    announcer: JoinHandle<()>,
    tray: JoinHandle<()>,
}

impl Backend {
    /// `data_dir`: [`DATA_DIR_ENV`]'s value, if set.
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            store: OnceLock::new(),
            running: Mutex::default(),
            panel: watch::Sender::new(false),
            start_at_login: StdMutex::default(),
            changed: Notify::new(),
        }
    }

    /// The running node, starting it if it isn't yet (or failed to before).
    pub async fn node<R: Runtime>(&self, app: &AppHandle<R>) -> Result<Node, String> {
        let mut running = self.running.lock().await;
        if let Some(running) = running.as_ref() {
            return Ok(running.node.clone());
        }
        let started = self.start(app).await?;
        let node = started.node.clone();
        *running = Some(started);
        Ok(node)
    }

    /// Stops the node and starts it again, picking up changed transport settings. If it can't
    /// start, the UI hears so.
    pub async fn restart<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        let mut running = self.running.lock().await;
        if let Some(old) = running.take() {
            old.stop().await;
        }
        match self.start(app).await {
            Ok(started) => {
                *running = Some(started);
                Ok(())
            }
            Err(error) => {
                emit(app, None);
                Err(error)
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(running) = self.running.lock().await.take() {
            running.stop().await;
        }
    }

    /// What `get_state` returns.
    pub fn state<R: Runtime>(&self, app: &AppHandle<R>, node: &Node) -> AppState {
        dto::app_state(node, self.start_at_login(app))
    }

    /// Start at login; `None` for an instance on its own data dir, which must leave the real
    /// login item alone.
    pub fn start_at_login<R: Runtime>(&self, app: &AppHandle<R>) -> Option<bool> {
        if self.data_dir.is_some() {
            return None;
        }
        let mut cached = self
            .start_at_login
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(*cached.get_or_insert_with(|| app.autolaunch().is_enabled().unwrap_or(false)))
    }

    pub fn set_start_at_login<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        on: bool,
    ) -> Result<(), String> {
        let Some(current) = self.start_at_login(app) else {
            return Err("Start at login isn't available for this instance".into());
        };
        if current == on {
            return Ok(());
        }
        let autolaunch = app.autolaunch();
        let toggled = if on {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        toggled.map_err(|error| format!("Couldn't change start at login: {error}"))?;
        *self
            .start_at_login
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(on);
        self.changed.notify_waiters();
        Ok(())
    }

    /// Called by the shell whenever the panel shows or hides.
    pub fn set_panel_visible<R: Runtime>(&self, app: &AppHandle<R>, visible: bool) {
        let shown = self.panel.send_if_modified(|current| {
            let changed = *current != visible;
            *current = visible;
            changed
        }) && visible;
        if shown && let Err(error) = app.emit(PANEL_SHOWN, ()) {
            tracing::warn!("emitting {PANEL_SHOWN}: {error}");
        }
    }

    async fn start<R: Runtime>(&self, app: &AppHandle<R>) -> Result<Running, String> {
        let data_dir = self
            .data_dir
            .clone()
            .or_else(NodeConfig::default_data_dir)
            .ok_or("this system has no app data directory")?;
        let store = match self.store.get() {
            Some(store) => store.clone(),
            None => {
                let store = Store::open(&data_dir).map_err(|error| format!("{error:#}"))?;
                self.store.get_or_init(|| store).clone()
            }
        };
        tracing::info!("starting node in {}", data_dir.display());
        let mut config = NodeConfig::new(data_dir);
        config.store = Some(store);
        let node = Node::start(config)
            .await
            .map_err(|error| format!("{error:#}"))?;
        let notifier =
            async_runtime::spawn(notify(app.clone(), node.clone(), self.panel.subscribe()));
        let announcer = async_runtime::spawn(announce::announce(app.clone(), node.clone()));
        let tray = async_runtime::spawn(tray::follow_sessions(app.clone(), node.clone()));
        Ok(Running {
            node,
            notifier,
            announcer,
            tray,
        })
    }
}

impl Running {
    async fn stop(self) {
        self.notifier.abort();
        self.announcer.abort();
        self.tray.abort();
        self.node.shutdown().await;
    }
}

/// While the panel shows, emits [`STATE_CHANGED`] whenever what `get_state` returns changed:
/// at once on node events and setting changes, otherwise at most every [`LIVE_INTERVAL`].
/// Once shown again, it catches up at once.
async fn notify<R: Runtime>(app: AppHandle<R>, node: Node, mut panel: watch::Receiver<bool>) {
    let backend = app.state::<Backend>();
    let mut events = node.events();
    let mut live = tokio::time::interval(LIVE_INTERVAL);
    live.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last = None;
    loop {
        if *panel.borrow_and_update() {
            tokio::select! {
                event = events.recv() => if let Err(RecvError::Closed) = event {
                    return;
                },
                _ = live.tick() => {}
                _ = backend.changed.notified() => {}
                changed = panel.changed() => if changed.is_err() {
                    return;
                },
            }
        } else {
            if panel.wait_for(|shown| *shown).await.is_err() {
                return;
            }
            // What happened meanwhile is in the state computed below.
            events = events.resubscribe();
        }
        if !*panel.borrow() {
            continue;
        }
        let state = backend.state(&app, &node);
        if last.as_ref() != Some(&state) {
            emit(&app, Some(&state));
            last = Some(state);
        }
    }
}

fn emit<R: Runtime>(app: &AppHandle<R>, state: Option<&AppState>) {
    if let Err(error) = app.emit(STATE_CHANGED, state) {
        tracing::warn!("emitting {STATE_CHANGED}: {error}");
    }
}
