//! Per-friend connection manager.
//!
//! QUIC fixes one ALPN per connection, so a friend has one connection per ALPN in use; iroh
//! shares the hole-punched path between them. The control connection is the one that matters:
//! it is kept up permanently, and the friend counts as online while its control session runs.
//! Connections on the other ALPNs are dialled on demand, cached, and dropped with it.
//! A friend that closes control with [`close::REMOVED`] removed us: we mark it in the store
//! and stop reaching out to them.
//!
//! Exactly one side dials control: the one with the lower endpoint id, redialling with
//! backoff. The other side "knocks" (dials and waits to be closed) when it has no session, so
//! the dialler redials at once instead of after its backoff. That covers restarts and
//! reconnects in either direction without two control connections racing each other.
//!
//! Beside the state each side pushes, a one-off message ([`PeerHandle::send`]) goes out on the
//! running control session; a knock or a leave that comes in goes to [`Knocks`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::EndpointId;
use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, timeout};

use crate::control;
use crate::knock::Knocks;
use crate::store::Store;
use crate::task::AbortOnDrop;
use crate::transport::{PathInfo, Transport, close, code, path_info};
use crate::tunnel::GuestTunnels;
use crate::wire::control::{ControlMessage, PeerState};
use crate::wire::{CONTROL_ALPN, T3_ALPN, TUNNEL_ALPN};

const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A session that lasted this long was healthy: the next redial starts without backoff.
const STABLE: Duration = Duration::from_secs(10);
/// How long the dialled side waits for the control stream to be opened.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a knock waits for the dialler to answer it.
const KNOCK_WAIT: Duration = Duration::from_secs(5);
/// Control connections queued for a friend's supervisor, and one-off messages for their control
/// session; more are turned away.
const QUEUE: usize = 4;

/// A friend's live state as this node sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkState {
    /// A control session is running.
    pub online: bool,
    /// What the friend last told us (name, versions, what they grant us), while online.
    pub remote: Option<PeerState>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("friend is offline")]
    Offline,
    #[error("could not reach friend: {0}")]
    Unreachable(String),
}

/// What a [`PeerHandle`] can open streams for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alpn {
    /// `coop/t3/1`, to the friend's host proxy.
    T3,
    /// `coop/tunnel/1`, to the friend's shared ports.
    Tunnel,
}

impl Alpn {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::T3 => T3_ALPN,
            Self::Tunnel => TUNNEL_ALPN,
        }
    }
}

#[derive(Debug)]
struct Link {
    id: EndpointId,
    transport: Arc<Transport>,
    store: Store,
    knocks: Arc<Knocks>,
    state: watch::Sender<LinkState>,
    control: Mutex<Option<Connection>>,
    /// One-off messages for the control session, sent while it runs (or the next one).
    outbox: mpsc::Sender<ControlMessage>,
    /// The dialled connection for each [`Alpn`], by its index.
    dialled: [Dialled; 2],
}

#[derive(Debug, Default)]
struct Dialled {
    conn: Mutex<Option<Connection>>,
    /// Held across a dial so concurrent opens share it; never needed to read or drop `conn`.
    dialling: tokio::sync::Mutex<()>,
}

/// One friend's connection, as other modules (guest proxy, tunnels, UI) use it.
#[derive(Debug, Clone)]
pub struct PeerHandle {
    link: Arc<Link>,
}

impl PeerHandle {
    pub fn id(&self) -> EndpointId {
        self.link.id
    }

    /// Online state and what the friend grants us. Changes on connect, disconnect and every
    /// grant/port update; the guest proxy drops T3 Code's socket (close 1012) when `online`,
    /// `remote.scopes` or `remote.permissions` change.
    pub fn state(&self) -> watch::Receiver<LinkState> {
        self.link.state.subscribe()
    }

    /// Direct vs relayed and RTT of the control connection, while online.
    pub fn path(&self) -> Option<PathInfo> {
        let control = self.link.control.lock().unwrap();
        control.as_ref().and_then(path_info)
    }

    /// Sends `message` on the control session once, beside the pushed state. Fails at once
    /// while the friend is offline; one that goes offline before it is out gets it on the next
    /// session.
    pub(crate) fn send(&self, message: ControlMessage) -> Result<(), OpenError> {
        if !self.link.state.borrow().online {
            return Err(OpenError::Offline);
        }
        self.link
            .outbox
            .try_send(message)
            .map_err(|_| OpenError::Unreachable("too much at once, try again".into()))
    }

    /// Opens a `coop/t3/1` stream to the friend's host proxy.
    pub async fn open_t3(&self) -> Result<(SendStream, RecvStream), OpenError> {
        self.open_bi(Alpn::T3).await
    }

    /// Opens a bi-stream on `alpn` over the friend's connection for it, dialling one if
    /// needed. Fails at once while the friend is offline.
    pub async fn open_bi(&self, alpn: Alpn) -> Result<(SendStream, RecvStream), OpenError> {
        self.link
            .connection(alpn)
            .await?
            .open_bi()
            .await
            .map_err(|error| OpenError::Unreachable(error.to_string()))
    }
}

#[derive(Debug)]
struct Running {
    handle: PeerHandle,
    control: mpsc::Sender<Connection>,
    tunnels: Arc<GuestTunnels>,
    tasks: Vec<AbortOnDrop>,
}

/// Every friend's link and the tasks that live as long as it.
#[derive(Debug)]
pub(crate) struct Peers {
    transport: Arc<Transport>,
    store: Store,
    knocks: Arc<Knocks>,
    running: Mutex<HashMap<EndpointId, Running>>,
}

impl Peers {
    pub(crate) fn new(transport: Arc<Transport>, store: Store, knocks: Arc<Knocks>) -> Self {
        Self {
            transport,
            store,
            knocks,
            running: Mutex::default(),
        }
    }

    /// Starts managing `id`, pushing `local` to them over control. `None` if already managed.
    pub(crate) fn add(
        &self,
        id: EndpointId,
        local: watch::Receiver<PeerState>,
    ) -> Option<(PeerHandle, Arc<GuestTunnels>)> {
        let mut running = self.running.lock().unwrap();
        if running.contains_key(&id) {
            return None;
        }
        let (outbox, outgoing) = mpsc::channel(QUEUE);
        let link = self.link(id, outbox);
        let (control, incoming) = mpsc::channel(QUEUE);
        let handle = PeerHandle { link: link.clone() };
        let tunnels = Arc::new(GuestTunnels::new(handle.clone(), self.store.clone()));
        let tasks = vec![AbortOnDrop::spawn(
            link.supervise(incoming, outgoing, local),
        )];
        running.insert(
            id,
            Running {
                handle: handle.clone(),
                control,
                tunnels: tunnels.clone(),
                tasks,
            },
        );
        Some((handle, tunnels))
    }

    /// A handle to someone who is not managed: offline for good, so it never reaches them.
    pub(crate) fn offline(&self, id: EndpointId) -> PeerHandle {
        PeerHandle {
            link: self.link(id, mpsc::channel(1).0),
        }
    }

    fn link(&self, id: EndpointId, outbox: mpsc::Sender<ControlMessage>) -> Arc<Link> {
        Arc::new(Link {
            id,
            transport: self.transport.clone(),
            store: self.store.clone(),
            knocks: self.knocks.clone(),
            state: watch::Sender::default(),
            control: Mutex::default(),
            outbox,
            dialled: Default::default(),
        })
    }

    /// Runs `task` until `id` is removed.
    pub(crate) fn attach(&self, id: EndpointId, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(running) = self.running.lock().unwrap().get_mut(&id) {
            running.tasks.push(AbortOnDrop::spawn(task));
        }
    }

    pub(crate) fn get(&self, id: &EndpointId) -> Option<PeerHandle> {
        let running = self.running.lock().unwrap();
        running.get(id).map(|running| running.handle.clone())
    }

    /// `id`'s guest-side tunnel listeners.
    pub(crate) fn tunnels(&self, id: &EndpointId) -> Option<Arc<GuestTunnels>> {
        let running = self.running.lock().unwrap();
        running.get(id).map(|running| running.tunnels.clone())
    }

    /// Every local port a guest tunnel listens on, for all friends.
    pub(crate) fn tunnel_ports(&self) -> Vec<u16> {
        let running = self.running.lock().unwrap();
        running
            .values()
            .flat_map(|running| running.tunnels.local_ports())
            .collect()
    }

    pub(crate) fn ids(&self) -> Vec<EndpointId> {
        self.running.lock().unwrap().keys().copied().collect()
    }

    /// Stops managing `id` and closes every connection with them at once, telling them why
    /// with `close_code`.
    pub(crate) fn remove(&self, id: &EndpointId, close_code: u32) {
        let removed = self.running.lock().unwrap().remove(id);
        // Offline before the cut, so a dial completing in between is dropped, not cached.
        if let Some(running) = &removed {
            running.handle.link.state.send_replace(LinkState::default());
        }
        self.transport.cut(id, close_code, b"removed");
    }

    /// Stops managing everyone, telling them this node is shutting down.
    pub(crate) fn clear(&self) {
        for id in self.ids() {
            self.remove(&id, close::SHUTDOWN);
        }
    }

    /// Hands an accepted control connection to its friend's supervisor.
    pub(crate) fn deliver_control(&self, conn: Connection) {
        let queue = {
            let running = self.running.lock().unwrap();
            running
                .get(&conn.remote_id())
                .map(|running| running.control.clone())
        };
        let Some(queue) = queue else {
            conn.close(code(close::NOT_FRIEND), b"not a friend");
            return;
        };
        if let Err(full) = queue.try_send(conn) {
            full.into_inner().close(code(close::DONE), b"busy");
        }
    }
}

enum Ended {
    /// The session ended on its own.
    Lost,
    /// The other side knocked: our session is stale, redial now.
    Redial,
    /// The other side dialled anew: continue on this connection.
    Replaced(Connection),
}

impl Link {
    async fn supervise(
        self: Arc<Self>,
        mut incoming: mpsc::Receiver<Connection>,
        mut outbox: mpsc::Receiver<ControlMessage>,
        local: watch::Receiver<PeerState>,
    ) {
        let dialer = self.transport.id() < self.id;
        let mut backoff = Backoff::default();
        let mut next = None;
        loop {
            let conn = match next.take() {
                Some(conn) => conn,
                None if dialer => self.dial(&mut incoming, &mut backoff).await,
                None => self.await_dial(&mut incoming, &mut backoff).await,
            };
            let started = Instant::now();
            let ended = self
                .run(&conn, dialer, &mut incoming, &mut outbox, local.clone())
                .await;
            let removed = matches!(
                conn.close_reason(),
                Some(ConnectionError::ApplicationClosed(close))
                    if close.error_code == code(close::REMOVED)
            );
            conn.close(code(close::DONE), b"session ended");
            self.went_offline();
            if removed {
                self.removed_by_peer();
                return;
            }
            if started.elapsed() >= STABLE {
                backoff.reset();
            }
            match ended {
                Ended::Lost => {}
                Ended::Redial => backoff.reset(),
                Ended::Replaced(conn) => next = Some(conn),
            }
        }
    }

    /// Dials control until it connects. A knock means the peer is reachable now: it skips the
    /// wait, and restarts a dial in flight (which may be stuck on stale addresses).
    async fn dial(
        &self,
        incoming: &mut mpsc::Receiver<Connection>,
        backoff: &mut Backoff,
    ) -> Connection {
        loop {
            let attempt = async {
                sleep(backoff.next()).await;
                self.transport.connect(self.id, CONTROL_ALPN).await
            };
            tokio::select! {
                result = attempt => match result {
                    Ok(conn) => return conn,
                    Err(error) => tracing::debug!(peer = %self.id.fmt_short(), "control dial failed: {error:#}"),
                },
                Some(knock) = incoming.recv() => {
                    answer_knock(knock);
                    backoff.reset();
                }
            }
        }
    }

    /// Waits to be dialled, knocking with backoff meanwhile.
    async fn await_dial(
        &self,
        incoming: &mut mpsc::Receiver<Connection>,
        backoff: &mut Backoff,
    ) -> Connection {
        loop {
            let knock = async {
                sleep(backoff.next()).await;
                if let Ok(conn) = self.transport.connect(self.id, CONTROL_ALPN).await {
                    let knock = Knock(conn);
                    let _ = timeout(KNOCK_WAIT, knock.0.closed()).await;
                }
            };
            tokio::select! {
                Some(conn) = incoming.recv() => {
                    if conn.close_reason().is_none() {
                        return conn;
                    }
                }
                _ = knock => {}
            }
        }
    }

    async fn run(
        &self,
        conn: &Connection,
        dialer: bool,
        incoming: &mut mpsc::Receiver<Connection>,
        outbox: &mut mpsc::Receiver<ControlMessage>,
        local: watch::Receiver<PeerState>,
    ) -> Ended {
        *self.control.lock().unwrap() = Some(conn.clone());
        // A knock or dial the peer gave up on before we got to it is no reason to end this.
        let next = async {
            loop {
                match incoming.recv().await {
                    Some(new) if new.close_reason().is_none() => return new,
                    Some(_) => {}
                    None => std::future::pending().await,
                }
            }
        };
        let session = async {
            let (send, recv) = if dialer {
                conn.open_bi().await?
            } else {
                timeout(OPEN_TIMEOUT, conn.accept_bi()).await??
            };
            control::session(send, recv, local, outbox, |message| match message {
                ControlMessage::Knock { session, text } => {
                    self.knocks.arrived(self.id, session, &text)
                }
                ControlMessage::Leave { session } => self.knocks.left(self.id, &session),
                ControlMessage::State(remote) => self.came_online(remote),
                ControlMessage::Heartbeat | ControlMessage::Unknown => {}
            })
            .await
        };
        tokio::select! {
            result = session => {
                if let Err(error) = result {
                    tracing::debug!(peer = %self.id.fmt_short(), "control session ended: {error:#}");
                }
                Ended::Lost
            }
            new = next => {
                conn.close(code(close::REPLACED), b"replaced");
                if dialer {
                    answer_knock(new);
                    Ended::Redial
                } else {
                    Ended::Replaced(new)
                }
            }
        }
    }

    fn came_online(&self, remote: PeerState) {
        let state = LinkState {
            online: true,
            remote: Some(remote),
        };
        self.state.send_if_modified(|current| {
            let changed = *current != state;
            *current = state;
            changed
        });
    }

    fn went_offline(&self) {
        *self.control.lock().unwrap() = None;
        self.state.send_if_modified(|current| {
            let changed = *current != LinkState::default();
            *current = LinkState::default();
            changed
        });
        for dialled in &self.dialled {
            if let Some(conn) = dialled.conn.lock().unwrap().take() {
                conn.close(code(close::DONE), b"offline");
            }
        }
    }

    /// Records that the friend removed us ([`crate::store::State::removed_by`]); the node stops
    /// running them on that change.
    fn removed_by_peer(&self) {
        tracing::info!(peer = %self.id.fmt_short(), "removed us as a friend");
        let marked = self.store.update(|state| state.removed_by(&self.id));
        if let Err(error) = marked {
            tracing::warn!("saving that {} removed us: {error:#}", self.id.fmt_short());
        }
    }

    /// The connection for `alpn`, dialling one unless a live one is cached. The slot lock is
    /// never held across the dial.
    async fn connection(&self, alpn: Alpn) -> Result<Connection, OpenError> {
        let dialled = &self.dialled[alpn as usize];
        if let Some(conn) = self.cached(dialled)? {
            return Ok(conn);
        }
        let _dialling = dialled.dialling.lock().await;
        if let Some(conn) = self.cached(dialled)? {
            return Ok(conn);
        }
        let conn = self
            .transport
            .connect(self.id, alpn.bytes())
            .await
            .map_err(|error| OpenError::Unreachable(format!("{error:#}")))?;
        let mut slot = dialled.conn.lock().unwrap();
        // Checked under the slot lock, which `went_offline` takes after going offline: a
        // connection dialled across a disconnect is dropped here or there, never kept.
        if !self.state.borrow().online {
            conn.close(code(close::DONE), b"offline");
            return Err(OpenError::Offline);
        }
        *slot = Some(conn.clone());
        Ok(conn)
    }

    fn cached(&self, dialled: &Dialled) -> Result<Option<Connection>, OpenError> {
        if !self.state.borrow().online {
            return Err(OpenError::Offline);
        }
        let conn = dialled.conn.lock().unwrap();
        Ok(conn.clone().filter(|conn| conn.close_reason().is_none()))
    }
}

fn answer_knock(knock: Connection) {
    knock.close(code(close::KNOCKED), b"dialling");
}

/// A knock in flight. Closed when dropped, also when a dial from the peer superseded it, so
/// the peer never takes a stale knock for a fresh one.
struct Knock(Connection);

impl Drop for Knock {
    fn drop(&mut self) {
        self.0.close(code(close::DONE), b"knock over");
    }
}

/// 0, 1, 2, 4 … 30 s.
#[derive(Debug, Default)]
struct Backoff {
    next: Duration,
}

impl Backoff {
    fn next(&mut self) -> Duration {
        let delay = self.next;
        self.next = (delay * 2).clamp(MIN_BACKOFF, MAX_BACKOFF);
        delay
    }

    fn reset(&mut self) {
        self.next = Duration::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_then_caps_and_resets() {
        let mut backoff = Backoff::default();
        let delays: Vec<u64> = (0..8).map(|_| backoff.next().as_secs()).collect();
        assert_eq!(delays, [0, 1, 2, 4, 8, 16, 30, 30]);
        backoff.reset();
        assert_eq!(backoff.next(), Duration::ZERO);
    }
}
