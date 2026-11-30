//! Where the host policy proxy plugs into the [`crate::Node`].
//!
//! The node owns transport, pairing, control and tunnels; everything that needs T3 Code
//! knowledge on the host side goes through [`Host`]. The node builds its `Host` once at start
//! from [`crate::NodeConfig::host`] (by default the policy proxy). The guest side plugs in
//! through [`crate::PeerHandle`] instead.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use iroh::EndpointId;
use iroh::endpoint::{RecvStream, SendStream};
use serde::Serialize;
use tokio::sync::watch;

use crate::store::{State, Store};
use crate::t3local::T3Local;
use crate::wire::control::SharedPort;

/// What a friend may do: the node hands the host their grant, computed from the store
/// (their forever share joined with the live sessions they are in).
pub use coop_policy::Grant;

/// The host module. It judges with the grant the node hands it, or with the grant of the
/// stream's QUIC-verified endpoint id, and denies everything that grant does not explicitly
/// allow.
pub trait Host: Send + Sync + 'static {
    /// What `grant` offers: the T3 Code scopes and the ports it lets a friend
    /// tunnel to. Pushed to the friend over control whenever the store or [`Refresh`] signals a
    /// change. A paused grant (a friend held off) offers no more than the base scopes, so their
    /// T3 Code stays signed in to an empty environment.
    fn offer(&self, grant: &Grant) -> Offer;

    /// Where a friend with `grant` may tunnel to `port` right now, `None` if nowhere. Asked for
    /// every new tunnel stream and again for open ones on every change; `None` closes them. May
    /// block briefly (it can look at the OS's sockets): called off the async workers.
    fn authorize_tunnel(&self, grant: &Grant, port: u16) -> Option<TunnelTarget>;

    /// Serves one `coop/t3/1` stream from `friend` (framing in [`crate::wire::t3`]).
    fn serve_t3(
        self: Arc<Self>,
        friend: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, ()>;

    /// This machine's T3 Code projects and their threads, for the sharing UI.
    fn projects(&self) -> BoxFuture<'_, anyhow::Result<Vec<ProjectInfo>>>;
}

/// The local addresses a tunnel connects to, tried in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelTarget(pub Vec<SocketAddr>);

impl TunnelTarget {
    /// Whatever answers on loopback: IPv4, then IPv6 (dev servers listen on either or both).
    pub fn loopback(port: u16) -> Self {
        Self(vec![
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        ])
    }
}

/// What a friend is granted; the default grants nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    /// T3 Code's legacy scope vocabulary (`AuthAccessTokenResult.scope`, `scopes`).
    pub scopes: Vec<String>,
    /// The exact scopes (`permissions`); a superset of `scopes`.
    pub permissions: Vec<String>,
    pub ports: Vec<SharedPort>,
    /// Titles of the shared projects the friend can see, for their app to show.
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub id: String,
    pub title: String,
    pub threads: Vec<ThreadInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadInfo {
    pub id: String,
    pub title: String,
    pub archived: bool,
}

/// What the node hands its [`Host`] when building it.
#[derive(Debug, Clone)]
pub struct HostContext {
    pub local_id: EndpointId,
    pub store: Store,
    pub t3: T3Local,
    pub refresh: Refresh,
    /// Where the host reports how its own connection to T3 Code is doing.
    pub connection: Connection,
}

/// Builds the node's [`Host`].
pub type HostFactory = Box<dyn FnOnce(HostContext) -> Arc<dyn Host> + Send>;

/// Tells the node that offers or tunnel authorizations changed for a reason the store does
/// not see (e.g. T3 Code discovered or lost a dev server).
#[derive(Debug, Clone)]
pub struct Refresh(Arc<watch::Sender<u64>>);

impl Refresh {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }

    pub fn notify(&self) {
        self.0.send_modify(|generation| *generation += 1);
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }
}

/// How the host's own connection to this machine's T3 Code is doing, for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum T3Connection {
    /// Not connected yet (or not reported by the host).
    Connecting,
    Connected {
        version: Option<String>,
    },
    /// Installed, but its server isn't up.
    NotRunning,
    NotInstalled,
    /// T3 Code runs, but this app can't use it, e.g. its CLI is missing or too old, or it
    /// refused this app's session.
    Failed(String),
}

/// The host's [`T3Connection`], as last reported.
#[derive(Debug, Clone)]
pub struct Connection(Arc<watch::Sender<T3Connection>>);

impl Connection {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(T3Connection::Connecting)))
    }

    pub fn set(&self, connection: T3Connection) {
        self.0.send_if_modified(|current| {
            let changed = *current != connection;
            *current = connection;
            changed
        });
    }

    pub fn get(&self) -> T3Connection {
        self.0.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<T3Connection> {
        self.0.subscribe()
    }
}

/// Anything that can change an [`Offer`] or a tunnel authorization: the store or a
/// [`Refresh`].
#[derive(Debug, Clone)]
pub(crate) struct Changes {
    store: watch::Receiver<State>,
    refresh: watch::Receiver<u64>,
}

impl Changes {
    pub(crate) fn new(store: &Store, refresh: &Refresh) -> Self {
        Self {
            store: store.subscribe(),
            refresh: refresh.subscribe(),
        }
    }

    pub(crate) fn mark_seen(&mut self) {
        self.store.mark_unchanged();
        self.refresh.mark_unchanged();
    }

    /// Waits for the next change; `false` once the node is gone.
    pub(crate) async fn next(&mut self) -> bool {
        tokio::select! {
            changed = self.store.changed() => changed.is_ok(),
            changed = self.refresh.changed() => changed.is_ok(),
        }
    }
}
