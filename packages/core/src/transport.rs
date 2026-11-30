//! The node's own iroh endpoint, the handshake allowlist, and the registry of
//! live connections that lets a removed friend be cut off at once. Beside it, short-lived
//! endpoints of other keys reachable the same ways (short invite codes, see `meet`).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow};
use chrono::Utc;
use iroh::address_lookup::{DnsAddressLookup, MemoryLookup, PkarrPublisher, PkarrResolver};
use iroh::endpoint::{
    AfterHandshakeOutcome, Builder, Connection, EndpointHooks, QuicTransportConfig, Side, VarInt,
    WeakConnectionHandle, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, Watcher};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use serde::Serialize;

use crate::store::Store;
use crate::wire::PAIR_ALPN;

/// QUIC keep-alive: a silent peer is noticed within [`IDLE_TIMEOUT`].
const KEEP_ALIVE: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one dial may take before it counts as failed.
pub(crate) const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Concurrent bi-streams a peer may hold open on one connection; T3 Code alone opens many.
const MAX_STREAMS: u32 = 1024;
const STREAM_WINDOW: u32 = 2 << 20;
const CONNECTION_WINDOW: u32 = 16 << 20;

/// Application close codes on our connections.
pub(crate) mod close {
    pub const NOT_FRIEND: u32 = 1;
    /// The closing side removed the other as a friend.
    pub const REMOVED: u32 = 2;
    /// A control knock was answered (see `peers`).
    pub const KNOCKED: u32 = 3;
    /// A newer control connection took this one's place.
    pub const REPLACED: u32 = 4;
    pub const DONE: u32 = 5;
    /// The closing side is shutting down; it will be back.
    pub const SHUTDOWN: u32 = 6;
}

pub(crate) fn code(code: u32) -> VarInt {
    VarInt::from_u32(code)
}

#[derive(Debug, Clone)]
pub enum Relay {
    /// n0's public relays.
    Default,
    /// A self-hosted `iroh-relay`.
    Custom(RelayUrl),
    Disabled,
}

#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub relay: Relay,
    /// n0 DNS/pkarr publishing + lookup and mDNS on the local network.
    pub discovery: bool,
    /// Bind to this address only instead of all interfaces on a random port.
    pub bind_addr: Option<SocketAddr>,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            relay: Relay::Default,
            discovery: true,
            bind_addr: None,
        }
    }
}

impl TransportConfig {
    /// Loopback only, no relay, no discovery: for tests and multi-instance dev on one machine.
    /// Peers are found through [`crate::Node::add_addr`].
    pub fn local() -> Self {
        Self {
            relay: Relay::Disabled,
            discovery: false,
            bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PathKind {
    Direct,
    Relayed,
}

/// How a connection currently travels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathInfo {
    pub kind: PathKind,
    pub rtt_ms: f64,
}

pub(crate) fn path_info(conn: &Connection) -> Option<PathInfo> {
    let paths = conn.paths();
    let path = paths
        .iter()
        .find(|path| path.is_selected())
        .or_else(|| paths.iter().next())?;
    Some(PathInfo {
        kind: if path.is_relay() {
            PathKind::Relayed
        } else {
            PathKind::Direct
        },
        rtt_ms: (path.rtt().as_secs_f64() * 10_000.0).round() / 10.0,
    })
}

/// Weak handles to every tracked connection by peer, each under its own key; an entry leaves
/// when its connection closes.
type Live = Mutex<HashMap<EndpointId, HashMap<u64, WeakConnectionHandle>>>;

#[derive(Debug)]
pub(crate) struct Transport {
    endpoint: Endpoint,
    config: TransportConfig,
    lookup: MemoryLookup,
    store: Store,
    live: Arc<Live>,
    next_key: AtomicU64,
}

impl Transport {
    pub(crate) async fn bind(
        key: SecretKey,
        config: &TransportConfig,
        store: Store,
    ) -> anyhow::Result<Self> {
        let quic = QuicTransportConfig::builder()
            .keep_alive_interval(KEEP_ALIVE)
            .max_idle_timeout(Some(IDLE_TIMEOUT.try_into()?))
            .max_concurrent_bidi_streams(MAX_STREAMS.into())
            .max_concurrent_uni_streams(0u32.into())
            .stream_receive_window(STREAM_WINDOW.into())
            .receive_window(CONNECTION_WINDOW.into())
            .build();
        let lookup = MemoryLookup::new();
        let endpoint = builder(key, config)?
            .hooks(Door {
                store: store.clone(),
            })
            .transport_config(quic)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .context("binding the iroh endpoint")?;
        Ok(Self {
            endpoint,
            config: config.clone(),
            lookup,
            store,
            live: Arc::default(),
            next_key: AtomicU64::new(0),
        })
    }

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub(crate) fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Binds another endpoint with `key`, serving `alpn` and reachable the same ways as this
    /// one (relay, discovery, bind address), but without its handshake allowlist: whoever
    /// reaches it gets in, so it must check them itself.
    pub(crate) async fn bind_beside(
        &self,
        key: SecretKey,
        alpn: &[u8],
    ) -> anyhow::Result<Endpoint> {
        builder(key, &self.config)?
            .alpns(vec![alpn.to_vec()])
            .bind()
            .await
            .context("binding a second iroh endpoint")
    }

    /// Whether endpoints are published and looked up through n0 DNS/pkarr and mDNS.
    pub(crate) fn discovery(&self) -> bool {
        self.config.discovery
    }

    /// Whether this endpoint should have a relay but holds no connection to one: most likely
    /// there is no internet.
    pub(crate) fn offline(&self) -> bool {
        !matches!(self.config.relay, Relay::Disabled)
            && !self
                .endpoint
                .home_relay_status()
                .get()
                .iter()
                .any(|relay| relay.is_connected())
    }

    /// Remembers where a peer can be reached, beside what discovery finds.
    pub(crate) fn add_addr(&self, addr: EndpointAddr) {
        self.lookup.add_endpoint_info(addr);
    }

    /// Dials `id` on `alpn` without tracking the connection: for peers that are not friends.
    pub(crate) async fn dial(&self, id: EndpointId, alpn: &[u8]) -> anyhow::Result<Connection> {
        tokio::time::timeout(DIAL_TIMEOUT, self.endpoint.connect(id, alpn))
            .await
            .map_err(|_| anyhow!("timed out reaching {}", id.fmt_short()))?
            .map_err(Into::into)
    }

    /// Dials friend `id` on `alpn` and tracks the connection.
    pub(crate) async fn connect(&self, id: EndpointId, alpn: &[u8]) -> anyhow::Result<Connection> {
        let conn = self.dial(id, alpn).await?;
        self.track(&conn);
        Ok(conn)
    }

    /// Tracks an accepted connection and closes it unless it comes from a friend. The
    /// handshake hook already turned strangers away; this closes the gap where a friend is
    /// removed between their handshake and this call.
    pub(crate) fn admit(&self, conn: &Connection) -> bool {
        self.track(conn);
        let friend = self.store.read(|state| state.is_friend(&conn.remote_id()));
        if !friend {
            conn.close(code(close::NOT_FRIEND), b"not a friend");
        }
        friend
    }

    /// Tracks a connection so [`Self::cut`] can close it. Only a weak handle is kept, so the
    /// connection still closes when its users drop it.
    fn track(&self, conn: &Connection) {
        let id = conn.remote_id();
        let key = self.next_key.fetch_add(1, Ordering::Relaxed);
        let weak = conn.weak_handle();
        let closed = weak.closed();
        self.live
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .insert(key, weak);
        let live = Arc::downgrade(&self.live);
        tokio::spawn(async move {
            closed.await;
            let Some(live) = live.upgrade() else { return };
            if let Entry::Occupied(mut conns) = live.lock().unwrap().entry(id) {
                conns.get_mut().remove(&key);
                if conns.get().is_empty() {
                    conns.remove();
                }
            }
        });
    }

    /// Closes every connection with `id`, both directions, all ALPNs, with `close_code`.
    pub(crate) fn cut(&self, id: &EndpointId, close_code: u32, reason: &[u8]) {
        let conns = self.live.lock().unwrap().remove(id).unwrap_or_default();
        for conn in conns.values().filter_map(WeakConnectionHandle::upgrade) {
            conn.close(code(close_code), reason);
        }
    }

    #[cfg(test)]
    fn tracked(&self, id: &EndpointId) -> usize {
        self.live.lock().unwrap().get(id).map_or(0, HashMap::len)
    }
}

/// An endpoint builder for `key` per `config`: relay, discovery and bind address.
fn builder(key: SecretKey, config: &TransportConfig) -> anyhow::Result<Builder> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(match &config.relay {
            Relay::Default => iroh::endpoint::default_relay_mode(),
            Relay::Custom(url) => RelayMode::custom([url.clone()]),
            Relay::Disabled => RelayMode::Disabled,
        });
    if config.discovery {
        builder = builder
            .address_lookup(PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns())
            .address_lookup(MdnsAddressLookup::builder());
    }
    if let Some(addr) = config.bind_addr {
        builder = builder.clear_ip_transports().bind_addr(addr)?;
    }
    Ok(builder)
}

/// Handshake allowlist: friends only ([`crate::store::State::friend`]), plus anyone on the pair
/// ALPN while an invite is open or a session is live
/// ([`crate::store::State::pairs_with_strangers`]).
#[derive(Debug)]
struct Door {
    store: Store,
}

impl EndpointHooks for Door {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        if conn.side() == Side::Client {
            return AfterHandshakeOutcome::Accept;
        }
        let id = conn.remote_id();
        let allowed = self.store.read(|state| {
            state.is_friend(&id)
                || (conn.alpn() == PAIR_ALPN && state.pairs_with_strangers(Utc::now()))
        });
        if allowed {
            AfterHandshakeOutcome::Accept
        } else {
            tracing::debug!(peer = %id.fmt_short(), "turned away at handshake");
            AfterHandshakeOutcome::Reject {
                error_code: code(close::NOT_FRIEND),
                reason: b"not a friend".to_vec(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Friend;
    use crate::wire::CONTROL_ALPN;
    #[tokio::test]
    async fn tracks_weakly_and_forgets_closed_connections() {
        let dir = tempfile::tempdir().unwrap();
        let local = TransportConfig::local();
        let a_store = Store::open(&dir.path().join("a")).unwrap();
        let a = Transport::bind(SecretKey::generate(), &local, a_store)
            .await
            .unwrap();
        let b_store = Store::open(&dir.path().join("b")).unwrap();
        b_store
            .update(|state| state.friends.insert(a.id(), Friend::default()))
            .unwrap();
        let b = Transport::bind(SecretKey::generate(), &local, b_store)
            .await
            .unwrap();
        b.endpoint().set_alpns(vec![CONTROL_ALPN.to_vec()]);
        a.add_addr(b.endpoint().addr());

        let (dialled, accepted) = tokio::join!(a.connect(b.id(), CONTROL_ALPN), async {
            b.endpoint().accept().await.unwrap().await.unwrap()
        });
        assert_eq!(a.tracked(&b.id()), 1);

        // The registry holds no strong handle: dropping the dialled one closes the connection.
        drop(dialled.unwrap());
        tokio::time::timeout(Duration::from_secs(5), accepted.closed())
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while a.tracked(&b.id()) > 0 {
            assert!(tokio::time::Instant::now() < deadline, "closed entry kept");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
