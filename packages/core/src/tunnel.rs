//! Dev-server tunnels (`coop/tunnel/1`, framing in [`crate::wire::tunnel`]).
//!
//! Host: each stream names a port; the [`Host`] decides, with the grant of the connection's
//! verified remote id, where it may connect (a dev server's own sockets only), and is asked
//! again on every change while the tunnel is open. Ports this node serves itself
//! ([`OwnPorts`]) are refused whatever the host says. Guest: the ports a friend advertises are
//! only listed; [`GuestTunnels::open`] binds a listener on loopback when the user asks, or
//! [`GuestTunnels::run`] as soon as a port is advertised if the user turned that on for the
//! friend. A listener stays until the user closes it, the port is withdrawn or the friend goes
//! offline. Each listens on IPv4 and IPv6 loopback, so `localhost:<port>` and the friend's
//! named host ([`crate::hostname`]) reach it whichever address a client tries first.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail};
use iroh::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::io::{Join, copy_bidirectional};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::host::grant;
use crate::pair::clean_text;
use crate::peers::{Alpn, LinkState, PeerHandle, Peers};
use crate::seams::{Changes, Host, TunnelTarget};
use crate::store::Store;
use crate::t3local::T3Local;
use crate::task::AbortOnDrop;
use crate::transport::Transport;
use crate::wire::tunnel::{TunnelRequest, TunnelResponse};
use crate::wire::{read_frame, write_frame};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Below this a port is privileged on unix; a friend's port is never mirrored there.
const FIRST_UNPRIVILEGED: u16 = 1024;
/// A free IPv4 loopback port may be taken on IPv6 loopback; so many tries for one free on both.
const FREE_PORT_TRIES: u32 = 8;
/// Longest reason for a refused tunnel kept from the friend.
const MAX_REASON_CHARS: usize = 120;
/// Tunnels open at once on one connection; more are refused. Each runs a socket scan on open
/// and on every change, so this keeps one friend from filling the blocking pool. Browsers stay
/// far below it.
const MAX_TUNNELS: usize = 128;

pub(crate) struct TunnelHandler {
    pub(crate) transport: Arc<Transport>,
    pub(crate) gate: Arc<Gate>,
    pub(crate) changes: Changes,
}

impl fmt::Debug for TunnelHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TunnelHandler")
    }
}

impl ProtocolHandler for TunnelHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if !self.transport.admit(&conn) {
            return Ok(());
        }
        let friend = conn.remote_id();
        // Dropped with the connection, so cutting a friend ends their tunnels too.
        let mut tunnels = JoinSet::new();
        loop {
            tokio::select! {
                accepted = conn.accept_bi() => {
                    let Ok((send, recv)) = accepted else { return Ok(()) };
                    if tunnels.len() >= MAX_TUNNELS {
                        tracing::debug!(peer = %friend.fmt_short(), "too many tunnels, refusing one");
                        continue;
                    }
                    let (gate, changes) = (self.gate.clone(), self.changes.clone());
                    tunnels.spawn(async move {
                        if let Err(error) = serve(&gate, changes, friend, send, recv).await {
                            tracing::debug!(peer = %friend.fmt_short(), "tunnel ended: {error:#}");
                        }
                    });
                }
                Some(_) = tunnels.join_next() => {}
            }
        }
    }
}

/// Decides which local ports a friend may tunnel to.
pub(crate) struct Gate {
    pub(crate) host: Arc<dyn Host>,
    pub(crate) own: OwnPorts,
}

impl Gate {
    /// Where `friend`'s tunnel to `port` may connect now. The host may look at the OS's
    /// sockets for it: off the async workers.
    async fn allows(self: &Arc<Self>, friend: EndpointId, port: u16) -> Option<TunnelTarget> {
        let gate = self.clone();
        tokio::task::spawn_blocking(move || {
            if gate.own.contains(port) {
                return None;
            }
            let grant = gate
                .own
                .store
                .read(|state| grant::effective(state, friend))?;
            gate.host.authorize_tunnel(&grant, port)
        })
        .await
        .ok()
        .flatten()
    }
}

/// Ports this node serves itself: its guest tunnels, its guest proxies and the local T3 Code
/// server. Offering or tunnelling to them would hand one friend's access to another.
#[derive(Clone)]
pub(crate) struct OwnPorts {
    pub(crate) peers: Arc<Peers>,
    pub(crate) store: Store,
    pub(crate) t3: T3Local,
}

impl OwnPorts {
    pub(crate) fn contains(&self, port: u16) -> bool {
        self.peers.tunnel_ports().contains(&port)
            || self.store.read(|state| {
                state
                    .friends
                    .values()
                    .any(|friend| friend.guest.port == Some(port))
            })
            || self.t3.port() == Some(port)
    }
}

async fn serve(
    gate: &Arc<Gate>,
    mut changes: Changes,
    friend: EndpointId,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let TunnelRequest { port } = timeout(REQUEST_TIMEOUT, read_frame(&mut recv)).await??;
    let denied = |reason: String| TunnelResponse::Denied { reason };
    // Seen before the check, so a change right after it still re-checks.
    changes.mark_seen();
    let tcp = match gate.allows(friend, port).await {
        Some(target) => connect_local(&target)
            .await
            .map_err(|_| denied(format!("nothing answers on port {port}"))),
        None => Err(denied(format!("port {port} is not shared with you"))),
    };
    let mut tcp = match tcp {
        Ok(tcp) => tcp,
        Err(response) => {
            write_frame(&mut send, &response).await?;
            send.finish()?;
            return Ok(());
        }
    };
    write_frame(&mut send, &TunnelResponse::Open).await?;
    let mut quic = tokio::io::join(recv, send);
    let revoked = async {
        while changes.next().await {
            if gate.allows(friend, port).await.is_none() {
                return;
            }
        }
    };
    tokio::select! {
        copied = copy_bidirectional(&mut tcp, &mut quic) => { copied?; }
        () = revoked => {
            let (_, mut send) = quic.into_inner();
            send.reset(0u32.into())?;
        }
    }
    Ok(())
}

/// The first of the target's addresses that answers.
async fn connect_local(target: &TunnelTarget) -> io::Result<TcpStream> {
    let mut failed = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for addr in &target.0 {
        match TcpStream::connect(addr).await {
            Ok(tcp) => return Ok(tcp),
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

/// Guest side for one friend: a listener for each of their ports open here, while the friend
/// is online and still shares it (a friend the user hides shares none). A port opens when the
/// user opens it, or as soon as it is shared while the user has the friend's ports open
/// automatically.
#[derive(Debug)]
pub(crate) struct GuestTunnels {
    peer: PeerHandle,
    store: Store,
    open: Mutex<Open>,
    /// Their port → its tunnel here, for the UI.
    ports: Arc<Ports>,
}

#[derive(Debug, Default)]
struct Open {
    listeners: BTreeMap<u16, Listener>,
    /// Ports the user closed: not opened automatically again until the friend shares them
    /// anew.
    closed: BTreeSet<u16>,
}

#[derive(Debug)]
struct Listener {
    local: u16,
    /// Opened automatically, not by the user: turning that off closes it.
    auto: bool,
    _forwarding: AbortOnDrop,
}

/// An open tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tunnel {
    /// Where it answers here.
    pub(crate) local: u16,
    /// Why the last connection through it failed, until one gets through.
    pub(crate) error: Option<String>,
}

impl GuestTunnels {
    pub(crate) fn new(peer: PeerHandle, store: Store) -> Self {
        Self {
            peer,
            store,
            open: Mutex::default(),
            ports: Arc::default(),
        }
    }

    pub(crate) fn ports(&self) -> watch::Receiver<BTreeMap<u16, Tunnel>> {
        self.ports.subscribe()
    }

    pub(crate) fn local_ports(&self) -> Vec<u16> {
        self.ports
            .borrow()
            .values()
            .map(|tunnel| tunnel.local)
            .collect()
    }

    /// Listens for the friend's `port` unless that is already done, and returns the local
    /// port. Fails unless the friend is online and shares `port`.
    pub(crate) fn open(&self, port: u16) -> anyhow::Result<u16> {
        // Lock order everywhere: `open`, then the link state.
        let mut open = self.open.lock().unwrap();
        if let Some(listener) = open.listeners.get_mut(&port) {
            // Opened by the user now, so it stays when opening automatically is turned off.
            listener.auto = false;
            return Ok(listener.local);
        }
        let hidden = self.store.read(|state| {
            state
                .friends
                .get(&self.peer.id())
                .is_some_and(|friend| friend.guest.hidden)
        });
        if hidden || !shares(&self.peer.state().borrow(), port) {
            bail!(
                "{} does not share port {port} right now",
                self.peer.id().fmt_short()
            );
        }
        let listener = self.listen(port, false)?;
        let local = listener.local;
        open.closed.remove(&port);
        open.listeners.insert(port, listener);
        self.publish(&open.listeners);
        Ok(local)
    }

    /// Stops listening for the friend's `port`; `false` if it was not open. It is not opened
    /// automatically again until the friend shares it anew.
    pub(crate) fn close(&self, port: u16) -> bool {
        let mut open = self.open.lock().unwrap();
        if open.listeners.remove(&port).is_none() {
            return false;
        }
        open.closed.insert(port);
        self.publish(&open.listeners);
        true
    }

    /// Keeps the listeners in step with what the friend shares and runs as long as the friend:
    /// closes them as ports are withdrawn or the friend goes offline, opens each shared port
    /// while the user has them open automatically, and calls `announce` once for each newly
    /// shared port, after opening it. A port stays the same one until the friend stops sharing
    /// it while online, so a reconnect neither announces it again nor reopens a closed one.
    pub(crate) async fn run(self: Arc<Self>, mut announce: impl FnMut(u16)) {
        let id = self.peer.id();
        let (mut link, mut store) = (self.peer.state(), self.store.subscribe());
        let mut known = BTreeSet::new();
        loop {
            let (auto, hidden) = {
                let state = store.borrow_and_update();
                let guest = state.friends.get(&id).map(|friend| &friend.guest);
                (
                    guest.is_some_and(|guest| guest.auto_open_ports),
                    guest.is_some_and(|guest| guest.hidden),
                )
            };
            let shared = {
                let state = link.borrow_and_update();
                state.online.then(|| {
                    if hidden {
                        BTreeSet::new()
                    } else {
                        shared_ports(&state).collect::<BTreeSet<u16>>()
                    }
                })
            };
            self.sync(shared.as_ref(), auto);
            if let Some(shared) = shared {
                shared.difference(&known).for_each(|port| announce(*port));
                known = shared;
            }
            let changed = tokio::select! {
                changed = link.changed() => changed,
                changed = store.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
        }
    }

    /// `shared`: the friend's ports while they are online.
    fn sync(&self, shared: Option<&BTreeSet<u16>>, auto: bool) {
        let mut open = self.open.lock().unwrap();
        let shares = |port: &u16| shared.is_some_and(|shared| shared.contains(port));
        open.listeners
            .retain(|port, listener| shares(port) && (auto || !listener.auto));
        if let Some(shared) = shared {
            open.closed.retain(|port| shared.contains(port));
            if auto {
                for &port in shared {
                    if open.listeners.contains_key(&port) || open.closed.contains(&port) {
                        continue;
                    }
                    match self.listen(port, true) {
                        Ok(listener) => {
                            open.listeners.insert(port, listener);
                        }
                        Err(error) => tracing::warn!("opening :{port} automatically: {error}"),
                    }
                }
            }
        }
        self.publish(&open.listeners);
    }

    fn listen(&self, port: u16, auto: bool) -> io::Result<Listener> {
        let listeners = listen(port)?;
        let local = listeners[0].local_addr()?.port();
        let forwarding = forward_all(self.peer.clone(), port, listeners, self.ports.clone());
        Ok(Listener {
            local,
            auto,
            _forwarding: AbortOnDrop::spawn(forwarding),
        })
    }

    fn publish(&self, listeners: &BTreeMap<u16, Listener>) {
        self.ports.send_if_modified(|ports| {
            let before = ports.len();
            ports.retain(|port, _| listeners.contains_key(port));
            let mut changed = ports.len() != before;
            for (&port, listener) in listeners {
                ports.entry(port).or_insert_with(|| {
                    changed = true;
                    Tunnel {
                        local: listener.local,
                        error: None,
                    }
                });
            }
            changed
        });
    }
}

fn shared_ports(state: &LinkState) -> impl Iterator<Item = u16> + '_ {
    state
        .remote
        .iter()
        .flat_map(|remote| &remote.ports)
        .map(|shared| shared.port)
}

fn shares(state: &LinkState, port: u16) -> bool {
    state.online && shared_ports(state).any(|shared| shared == port)
}

type Ports = watch::Sender<BTreeMap<u16, Tunnel>>;

/// Forwards what each of `listeners` (one port, both loopbacks) accepts until dropped.
async fn forward_all(peer: PeerHandle, port: u16, listeners: Vec<TcpListener>, ports: Arc<Ports>) {
    let mut accepting = JoinSet::new();
    for listener in listeners {
        accepting.spawn(accept_all(peer.clone(), port, listener, ports.clone()));
    }
    while accepting.join_next().await.is_some() {}
}

async fn accept_all(peer: PeerHandle, port: u16, listener: TcpListener, ports: Arc<Ports>) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    let (peer, ports) = (peer.clone(), ports.clone());
                    conns.spawn(async move {
                        if let Err(error) = forward(&peer, port, socket, &ports).await {
                            tracing::debug!(peer = %peer.id().fmt_short(), "tunnel to :{port} ended: {error:#}");
                        }
                    });
                }
                Err(error) => {
                    tracing::warn!("tunnel listener for :{port} failed: {error}");
                    return;
                }
            },
            Some(_) = conns.join_next() => {}
        }
    }
}

/// Pipes `socket` to the friend's `port`, noting on the tunnel whether it got through.
async fn forward(
    peer: &PeerHandle,
    port: u16,
    mut socket: TcpStream,
    ports: &Ports,
) -> anyhow::Result<()> {
    let connected = connect(peer, port).await;
    let error = connected.as_ref().err().map(|error| format!("{error:#}"));
    ports.send_if_modified(|ports| match ports.get_mut(&port) {
        Some(tunnel) if tunnel.error != error => {
            tunnel.error = error;
            true
        }
        _ => false,
    });
    let mut quic = connected?;
    copy_bidirectional(&mut socket, &mut quic).await?;
    Ok(())
}

/// A stream to the friend's `port`, once their host let it through.
async fn connect(peer: &PeerHandle, port: u16) -> anyhow::Result<Join<RecvStream, SendStream>> {
    let (mut send, mut recv) = peer
        .open_bi(Alpn::Tunnel)
        .await
        .map_err(|_| anyhow!("can't reach {} right now", peer.id().fmt_short()))?;
    write_frame(&mut send, &TunnelRequest { port }).await?;
    match timeout(REQUEST_TIMEOUT, read_frame(&mut recv)).await {
        Ok(Ok(TunnelResponse::Open)) => Ok(tokio::io::join(recv, send)),
        Ok(Ok(TunnelResponse::Denied { reason })) => bail!(clean_text(&reason, MAX_REASON_CHARS)),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => bail!("no answer from their side"),
    }
}

/// Listens on loopback at `port` when `port` is unprivileged and nothing else on this machine
/// uses it on any address, else on a free port the OS picks (its ephemeral range, so no other
/// likely dev-server port is taken). The listeners are exclusive (no `SO_REUSEADDR`), so they
/// never shadow a local server; the wildcard probes catch a server on `0.0.0.0`/`::`, which
/// Windows would otherwise let a loopback listener shadow.
fn listen(port: u16) -> io::Result<Vec<TcpListener>> {
    let taken = |ip: IpAddr| matches!(bind(SocketAddr::new(ip, port)), Err(error) if error.kind() == io::ErrorKind::AddrInUse);
    if port >= FIRST_UNPRIVILEGED
        && !taken(Ipv4Addr::UNSPECIFIED.into())
        && !taken(Ipv6Addr::UNSPECIFIED.into())
        && let Ok(listeners) = listen_loopback(port)
    {
        return Ok(listeners);
    }
    let mut tries = 1;
    loop {
        match listen_loopback(0) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse && tries < FREE_PORT_TRIES => {
                tries += 1;
            }
            listened => return listened,
        }
    }
}

/// Listens on `127.0.0.1:port` (any free port for 0) and on the same port of `::1`, unless the
/// machine has no IPv6 loopback. Fails if the port is taken on either.
fn listen_loopback(port: u16) -> io::Result<Vec<TcpListener>> {
    let v4 = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    let port = v4.local_addr()?.port();
    let mut listeners = vec![v4.listen(1024)?];
    match bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
        Ok(v6) => listeners.push(v6.listen(1024)?),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
        // No IPv6 loopback here: clients find nothing on `::1` and try `127.0.0.1`.
        Err(error) => tracing::debug!("no IPv6 loopback for :{port}: {error}"),
    }
    Ok(listeners)
}

fn bind(addr: SocketAddr) -> io::Result<TcpSocket> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.bind(addr)?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one port `listeners` share, and whether IPv6 loopback is among them.
    fn port_of(listeners: &[TcpListener]) -> (u16, bool) {
        let addrs: Vec<SocketAddr> = listeners.iter().map(|l| l.local_addr().unwrap()).collect();
        assert_eq!(addrs[0].ip(), IpAddr::from(Ipv4Addr::LOCALHOST));
        assert!(addrs.iter().all(|addr| addr.port() == addrs[0].port()));
        assert!(addrs.iter().all(|addr| addr.ip().is_loopback()));
        (addrs[0].port(), addrs.len() == 2)
    }

    fn has_ipv6_loopback() -> bool {
        std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok()
    }

    #[tokio::test]
    async fn falls_back_when_the_port_is_taken() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let (local, _) = port_of(&listen(port).unwrap());
        assert_ne!(local, port);
    }

    /// Vite on recent Node listens on `::1` only: `localhost:<port>` is that server's here.
    #[tokio::test]
    async fn falls_back_when_the_port_is_taken_on_ipv6_loopback_only() {
        let Ok(taken) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else {
            return; // No IPv6 loopback on this machine.
        };
        let port = taken.local_addr().unwrap().port();
        let (local, _) = port_of(&listen(port).unwrap());
        assert_ne!(local, port);
    }

    #[tokio::test]
    async fn mirrors_a_free_port_on_both_loopbacks() {
        // Another socket (parallel tests) may grab a freed port in between; a few tries.
        for _ in 0..5 {
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let (local, both) = port_of(&listen(port).unwrap());
            if local == port {
                assert_eq!(both, has_ipv6_loopback());
                return;
            }
        }
        panic!("never mirrored a free port");
    }

    #[tokio::test]
    async fn never_mirrors_a_privileged_port() {
        for port in [80, 443, 1023] {
            let (local, both) = port_of(&listen(port).unwrap());
            assert!(local >= FIRST_UNPRIVILEGED, "{port} mirrored as {local}");
            assert_eq!(both, has_ipv6_loopback());
        }
    }

    #[tokio::test]
    async fn reaches_a_server_on_ipv6_loopback_only() {
        let Ok(server) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else {
            return; // No IPv6 loopback on this machine.
        };
        let port = server.local_addr().unwrap().port();
        // Nothing may answer on the IPv4 side of the same port for this to test anything.
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_ok()
        {
            return;
        }
        connect_local(&TunnelTarget::loopback(port)).await.unwrap();
        // A dev server's tunnel reaches only the sockets its scan found.
        let v4_only = TunnelTarget(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]);
        assert!(connect_local(&v4_only).await.is_err());
    }
}
