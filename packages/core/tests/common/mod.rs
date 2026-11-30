//! Two (or more) real nodes in one process: loopback only, no relay, no discovery.

#![allow(dead_code)] // Each test binary uses its own subset.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use coop_core::seams::{Grant, Host, HostContext, Offer, ProjectInfo, Refresh, TunnelTarget};
use coop_core::store::TerminalAccess;
use coop_core::transport::TransportConfig;
use coop_core::wire::control::SharedPort;
use coop_core::wire::t3::{T3Request, T3Response};
use coop_core::wire::{read_frame, write_frame};
use coop_core::{EndpointId, Node, NodeConfig, RecvStream, SendStream};
use futures_util::future::BoxFuture;
use tempfile::TempDir;
use tokio::net::TcpStream;

/// Where every test node's own T3 Code server would answer (nothing does).
pub const T3_PORT: u16 = 9;
/// The project (id and title) every discovered dev server runs in.
pub const DEV_PROJECT: &str = "game";

/// Serves one `coop/t3/1` stream in place of the host's T3 Code proxy.
pub type T3Backend = Arc<dyn Fn(SendStream, RecvStream) -> BoxFuture<'static, ()> + Send + Sync>;

/// Offers per grant: read always, operate with any project (listed, or every project),
/// `terminal:read` (an exact scope only, as the real host grants it) with any terminal access,
/// ports shared by hand plus `discovered` (they run in project [`DEV_PROJECT`]: offered where
/// its grant shares dev servers, but for the ports it excludes), the listed projects. Tunnels to exactly the offered ports.
/// Answers T3 streams with 503 unless given a [`T3Backend`].
pub struct TestHost {
    refresh: Refresh,
    discovered: Mutex<BTreeSet<u16>>,
    t3: Mutex<Option<T3Backend>>,
}

impl TestHost {
    /// Simulates T3 Code discovering a dev server.
    pub fn discover(&self, port: u16) {
        self.discovered.lock().unwrap().insert(port);
        self.refresh.notify();
    }

    /// Simulates T3 Code losing a dev server.
    pub fn forget(&self, port: u16) {
        self.discovered.lock().unwrap().remove(&port);
        self.refresh.notify();
    }

    pub fn serve_t3_with(&self, backend: T3Backend) {
        *self.t3.lock().unwrap() = Some(backend);
    }

    fn ports(&self, grant: &Grant) -> BTreeSet<u16> {
        if grant.paused {
            return BTreeSet::new();
        }
        let mut ports = grant.shared_ports.clone();
        let discovered = self.discovered.lock().unwrap();
        ports.extend(
            discovered
                .iter()
                .filter(|port| grant.serves(DEV_PROJECT, **port, &[])),
        );
        ports
    }
}

impl Host for TestHost {
    fn offer(&self, grant: &Grant) -> Offer {
        let mut scopes = vec!["orchestration:read".to_owned()];
        if grant.grants().next().is_some() {
            scopes.push("orchestration:operate".to_owned());
        }
        let mut permissions = scopes.clone();
        if grant.terminal != TerminalAccess::Off {
            permissions.push("terminal:read".to_owned());
        }
        let discovered = self.discovered.lock().unwrap().clone();
        let ports = self
            .ports(grant)
            .into_iter()
            .map(|port| SharedPort {
                port,
                project_id: discovered.contains(&port).then(|| DEV_PROJECT.to_owned()),
                project_title: discovered.contains(&port).then(|| DEV_PROJECT.to_owned()),
                label: Some(format!("port {port}")),
                ..SharedPort::default()
            })
            .collect();
        Offer {
            permissions,
            scopes,
            ports,
            projects: grant.projects.keys().map(|id| id.0.clone()).collect(),
        }
    }

    fn authorize_tunnel(&self, grant: &Grant, port: u16) -> Option<TunnelTarget> {
        self.ports(grant)
            .contains(&port)
            .then(|| TunnelTarget::loopback(port))
    }

    fn serve_t3(
        self: Arc<Self>,
        _friend: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, ()> {
        match self.t3.lock().unwrap().clone() {
            Some(backend) => backend(send, recv),
            None => Box::pin(respond_unavailable(send, recv)),
        }
    }

    fn projects(&self) -> BoxFuture<'_, anyhow::Result<Vec<ProjectInfo>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Answers a `coop/t3/1` stream (HTTP or WebSocket) with `503 Service Unavailable`, as a host
/// that cannot serve does.
async fn respond_unavailable(mut send: SendStream, mut recv: RecvStream) {
    if read_frame::<T3Request>(&mut recv).await.is_ok() {
        let unavailable = T3Response::Http {
            status: 503,
            headers: vec![("content-type".into(), "application/json".into())],
        };
        if write_frame(&mut send, &unavailable).await.is_ok()
            && send.write_all(br#"{"error":"unavailable"}"#).await.is_ok()
        {
            let _ = send.finish();
        }
    }
}

pub struct TestNode {
    pub node: Node,
    pub host: Arc<TestHost>,
    pub dir: Arc<TempDir>,
}

impl std::ops::Deref for TestNode {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.node
    }
}

pub async fn node(name: &str) -> TestNode {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    start(name, dir).await
}

/// A node with its config changed by `configure`.
pub async fn node_with(name: &str, configure: impl FnOnce(&mut NodeConfig)) -> TestNode {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    start_with(name, dir, configure).await
}

/// Starts a node on `dir` (again, for restarts).
pub async fn start(name: &str, dir: Arc<TempDir>) -> TestNode {
    start_with(name, dir, |_| {}).await
}

async fn start_with(
    name: &str,
    dir: Arc<TempDir>,
    configure: impl FnOnce(&mut NodeConfig),
) -> TestNode {
    let slot: Arc<Mutex<Option<Arc<TestHost>>>> = Arc::default();
    let mut config = NodeConfig::new(dir.path().join("data"));
    config.transport = TransportConfig::local();
    config.t3_home = dir.path().join("t3");
    config.t3_origin = Some(format!("http://127.0.0.1:{T3_PORT}"));
    config.host = {
        let slot = slot.clone();
        Box::new(move |ctx: HostContext| {
            let host = Arc::new(TestHost {
                refresh: ctx.refresh,
                discovered: Mutex::default(),
                t3: Mutex::default(),
            });
            *slot.lock().unwrap() = Some(host.clone());
            host
        })
    };
    configure(&mut config);
    let node = Node::start(config).await.unwrap();
    node.set_display_name(name).unwrap();
    let host = slot.lock().unwrap().take().unwrap();
    TestNode { node, host, dir }
}

/// Lets each node find the other (what discovery does outside tests).
pub fn introduce(a: &Node, b: &Node) {
    a.add_addr(b.addr());
    b.add_addr(a.addr());
}

/// `b` asks `a` to be friends by `a`'s invite `code`, `a` accepts, and both see each other online.
pub async fn befriend_by(a: &Node, b: &Node, code: &str) {
    assert_eq!(b.enter_code(code).await.unwrap().host, a.id());
    let check = b.joining().unwrap().check;
    let asks = || a.knocks().into_iter().find(|knock| knock.check == check);
    eventually("the request", || asks().is_some()).await;
    a.accept_knock(&asks().unwrap().id).unwrap();
    wait_online(a, b).await;
}

/// [`befriend_by`] a new invite of `a`.
pub async fn befriend(a: &Node, b: &Node) {
    introduce(a, b);
    let invite = a.create_invite().await.unwrap();
    befriend_by(a, b, &invite.code).await;
}

/// `host` invites `guest` to its session `id` and `guest` accepts; returns once `host` has them
/// as a member.
pub async fn join(host: &Node, guest: &Node, id: &str) {
    host.invite_to_session(id, &guest.id()).unwrap();
    eventually("the invite reaches them", || {
        invited(guest, &host.id()).iter().any(|invite| invite == id)
    })
    .await;
    guest.accept_session_invite(&host.id(), id).unwrap();
    eventually("a member", || {
        host.sessions()
            .iter()
            .any(|session| session.id == id && session.friends.contains(&guest.id()))
    })
    .await;
}

/// The ids of `friend`'s sessions they invite `node` to, as `node` last heard.
pub fn invited(node: &Node, friend: &EndpointId) -> Vec<String> {
    let remote = node.friend(friend).and_then(|friend| friend.remote);
    remote
        .map(|remote| remote.invites.into_iter().map(|invite| invite.id).collect())
        .unwrap_or_default()
}

pub async fn wait_online(a: &Node, b: &Node) {
    eventually("both online", || online(a, &b.id()) && online(b, &a.id())).await;
}

/// Shuts `goes` down, waits until `stays` sees it offline, and starts it again on its data dir.
pub async fn restart(stays: &TestNode, goes: TestNode) -> TestNode {
    let name = goes.store().read(|state| state.display_name.clone());
    let (id, dir) = (goes.id(), goes.dir.clone());
    goes.shutdown().await;
    drop(goes);
    eventually("offline after shutdown", || !online(stays, &id)).await;
    assert!(
        !stays.friend(&id).unwrap().removed_by_peer,
        "a shutdown is not a removal"
    );
    let back = start(&name, dir).await;
    assert_eq!(back.id(), id, "same identity after a restart");
    introduce(stays, &back);
    wait_online(stays, &back).await;
    back
}

pub fn online(node: &Node, friend: &EndpointId) -> bool {
    node.friend(friend).is_some_and(|friend| friend.online)
}

/// Polls `check` until it holds, failing after 20 s.
pub async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until nothing accepts on loopback `port`: a closed tunnel's listeners go with its
/// aborted task, a moment after the close returns.
pub async fn refused(port: u16) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .is_ok()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "port {port} still accepts"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
