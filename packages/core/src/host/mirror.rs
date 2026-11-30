//! The host's own T3 Code state as the policy reads it: a [`World`] fed by this app's owner-level
//! subscriptions on the local server, reconnecting with backoff. Until a whole shell snapshot
//! has arrived (and whenever the feed is down) there is no mirror, and the proxy fails closed.
//!
//! Readers get an immutable snapshot and judge with no lock held. The feed applies each frame
//! to its own copy off the async workers and publishes a fresh snapshot when the world changed:
//! one copy of the world per change, which is small (ids, titles and roots of projects and
//! threads) and changes a few times a second at most, against every frame of every friend
//! reading it.
//! How the feed is doing is what the node reports as its [`T3Connection`].
//!
//! The world also carries the dev servers the host's own scan ([`super::servers`]) placed in
//! its projects; they outlive a reconnection to T3 Code, and the scan is told when what it
//! places them by changes.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use coop_policy::rpc::{Feed, FeedError, FeedOutput};
use coop_policy::{DevServer, LocalServer, ProjectId, ProjectInfo, ThreadId, World};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::upstream::{Upstream, UpstreamError};
use crate::seams::{Connection, Refresh, T3Connection};
use crate::t3local::{T3Local, T3Status};

const FEED_TARGET: &str = "/ws?orchestrationProtocol=2";
const MIN_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// While T3 Code runs but refuses this app (each retry may run its CLI), retries are rarer.
const FAILED_MIN_BACKOFF: Duration = Duration::from_secs(5);
const FAILED_MAX_BACKOFF: Duration = Duration::from_secs(120);
/// A feed that lived this long was healthy: the next retry starts quickly again.
const HEALTHY: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) struct Mirror {
    state: Mutex<Mirrored>,
    /// Told whenever what friends are offered may have changed.
    refresh: Refresh,
    /// Wakes the scan when what places dev servers changed.
    places: Notify,
}

#[derive(Debug, Default)]
struct Mirrored {
    /// `None` while there is no mirror.
    world: Option<Arc<World>>,
    dev_servers: Vec<DevServer>,
    /// What offers read, as of the last refresh.
    offered: Option<(Places, Vec<DevServer>)>,
}

/// What places dev servers, and offers read besides them: projects, threads' worktrees and
/// lineage, and T3's own servers (not threads' titles, status or messages).
#[derive(Debug, PartialEq)]
struct Places {
    projects: Vec<ProjectInfo>,
    threads: Vec<(ThreadId, ProjectId, Option<String>, Option<ThreadId>)>,
    servers: Vec<LocalServer>,
}

impl Places {
    fn of(world: &World) -> Self {
        let mut threads: Vec<_> = world
            .threads()
            .map(|t| {
                let parent = t.inherits_from.clone();
                (
                    t.id.clone(),
                    t.project_id.clone(),
                    t.worktree_path.clone(),
                    parent,
                )
            })
            .collect();
        threads.sort_unstable();
        Self {
            projects: world.projects().cloned().collect(),
            threads,
            servers: world.local_servers().to_vec(),
        }
    }
}

impl Mirror {
    pub(super) fn new(refresh: Refresh) -> Self {
        Self {
            state: Mutex::default(),
            refresh,
            places: Notify::new(),
        }
    }

    /// The mirrored world, `None` while there is none.
    pub(super) fn world(&self) -> Option<Arc<World>> {
        self.lock().world.clone()
    }

    /// Changes whenever what friends are offered may have changed, dev servers among it.
    pub(super) fn offers(&self) -> watch::Receiver<u64> {
        self.refresh.subscribe()
    }

    /// Resolves once the mirrored world has `thread`.
    pub(super) async fn caught_up_with(&self, thread: &ThreadId) {
        // Subscribed before the first look, so no change slips past. Not `wait_for`: `publish`
        // notifies with the state locked, which looking under the watch's lock would deadlock.
        let mut offers = self.offers();
        while !self
            .world()
            .is_some_and(|world| world.thread(thread.as_str()).is_some())
        {
            if offers.changed().await.is_err() {
                return;
            }
        }
    }

    /// Resolves once what places dev servers changed since the last call.
    pub(super) async fn places_changed(&self) {
        self.places.notified().await;
    }

    /// The scan's latest dev servers, carried into every world from now on.
    pub(super) fn set_dev_servers(&self, servers: Vec<DevServer>) {
        let mut state = self.lock();
        if state.dev_servers == servers {
            return;
        }
        if let Some(world) = &mut state.world {
            Arc::make_mut(world).set_dev_servers(servers.clone());
        }
        state.dev_servers = servers;
        self.offered(&mut state);
    }

    fn publish(&self, mut world: World) {
        let mut state = self.lock();
        world.set_dev_servers(state.dev_servers.clone());
        state.world = Some(Arc::new(world));
        self.offered(&mut state);
    }

    fn reset(&self) {
        let mut state = self.lock();
        state.world = None;
        self.offered(&mut state);
    }

    /// Refreshes offers, and wakes the scan, for what changed since last time.
    fn offered(&self, state: &mut Mirrored) {
        let now = state
            .world
            .as_ref()
            .map(|world| (Places::of(world), state.dev_servers.clone()));
        if now == state.offered {
            return;
        }
        let places = now.as_ref().map(|(places, _)| places);
        if places != state.offered.as_ref().map(|(places, _)| places) {
            self.places.notify_one();
        }
        state.offered = now;
        self.refresh.notify();
    }

    fn lock(&self) -> MutexGuard<'_, Mirrored> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn synced(&self) -> bool {
        self.lock().world.is_some()
    }
}

/// The feed and the world it builds, owned by the task that follows T3 Code.
#[derive(Default)]
struct Following {
    feed: Feed,
    world: World,
}

impl Following {
    /// Applies one frame; also the snapshot to publish when the world changed and is whole.
    fn apply(&mut self, text: &str) -> Result<(FeedOutput, Option<World>), FeedError> {
        let out = self.feed.on_frame(&mut self.world, text)?;
        let snapshot = (out.changed && self.feed.synced()).then(|| self.world.clone());
        Ok((out, snapshot))
    }
}

/// Keeps `mirror` fed for as long as it runs, telling the node through the mirror's refresh
/// whenever what friends are offered may have changed, and through `connection` how the feed
/// is doing.
pub(super) async fn run(
    mirror: Arc<Mirror>,
    upstream: Arc<Upstream>,
    t3: T3Local,
    connection: Connection,
) {
    let mut backoff = MIN_BACKOFF;
    loop {
        let started = Instant::now();
        let status = attempt(&mirror, &upstream, &t3, &connection).await;
        let failed = matches!(status, T3Connection::Failed(_));
        match &status {
            // Once per distinct failure: it repeats on every retry.
            T3Connection::Failed(reason) if connection.get() != status => {
                tracing::warn!("T3 Code runs, but this app can't connect to it: {reason}");
            }
            status => tracing::debug!("T3 Code mirror stopped: {status:?}"),
        }
        connection.set(status);
        if started.elapsed() >= HEALTHY {
            backoff = MIN_BACKOFF;
        }
        if failed {
            backoff = backoff.max(FAILED_MIN_BACKOFF);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(if failed {
            FAILED_MAX_BACKOFF
        } else {
            MAX_BACKOFF
        });
    }
}

/// Follows T3 Code once, if it runs, and returns why that ended. Its CLI is only ever run (to
/// issue this app's session) while its server answers.
async fn attempt(
    mirror: &Mirror,
    upstream: &Upstream,
    t3: &T3Local,
    connection: &Connection,
) -> T3Connection {
    if !matches!(t3.status().await, T3Status::Running { .. }) {
        return not_running(t3);
    }
    let ended = follow(mirror, upstream, t3, connection).await;
    mirror.reset();
    if !matches!(t3.status().await, T3Status::Running { .. }) {
        return not_running(t3);
    }
    let reason = match ended.downcast_ref::<UpstreamError>() {
        Some(UpstreamError::Unavailable(error)) => format!("{error:#}"),
        _ => format!("{ended:#}"),
    };
    T3Connection::Failed(reason)
}

fn not_running(t3: &T3Local) -> T3Connection {
    if t3.cli().is_some() {
        T3Connection::NotRunning
    } else {
        T3Connection::NotInstalled
    }
}

async fn follow(
    mirror: &Mirror,
    upstream: &Upstream,
    t3: &T3Local,
    connection: &Connection,
) -> anyhow::Error {
    let mut socket = match upstream.websocket(FEED_TARGET).await {
        Ok(socket) => socket,
        Err(error) => return error.into(),
    };
    for request in Feed::requests() {
        if let Err(error) = socket.send(Message::text(request)).await {
            return error.into();
        }
    }
    let mut following = Following::default();
    loop {
        let text = match socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_))) | None => {
                return anyhow::anyhow!("T3 Code closed the feed");
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => return error.into(),
        };
        // Snapshots run to several MB: parsed and copied on the blocking pool.
        let applied = tokio::task::spawn_blocking(move || {
            let applied = following.apply(&text);
            (following, applied)
        })
        .await;
        let (out, snapshot) = match applied {
            Ok((back, Ok(applied))) => {
                following = back;
                applied
            }
            Ok((_, Err(error))) => return error.into(),
            Err(error) => return error.into(),
        };
        for ack in out.upstream {
            if let Err(error) = socket.send(Message::text(ack)).await {
                return error.into();
            }
        }
        if let Some(snapshot) = snapshot {
            mirror.publish(snapshot);
        }
        if mirror.synced() && !matches!(connection.get(), T3Connection::Connected { .. }) {
            let version = t3.server_version();
            connection.set(T3Connection::Connected { version });
        }
    }
}
