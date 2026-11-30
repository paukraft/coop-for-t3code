//! Guest localhost proxy: how a friend's T3 Code environment appears to the
//! local T3 Code app, at `http://localhost:<fixed port per friend>`.
//!
//! The proxy is its own auth server towards T3 Code ([`auth`]): a one-time pairing code
//! ([`pair_link`]) buys a long-lived client token, and the token buys short-lived tickets for
//! sockets and media. Everything else is carried to the friend's host proxy over `coop/t3/1`
//! ([`forward`], [`socket`]) without the local credentials; the host holds its own. What the
//! friend grants is theirs to say: the host answers `/api/auth/session` itself, and the scopes
//! pushed over control (`LinkState::remote`) back the token response and drop T3 Code's
//! sockets (close 1012) when they change.
//!
//! T3 Code's server links the environment too, for its agents ([`link`]): the proxy answers that
//! sign-in itself as well ([`sign_in`]), and fronts the agents' tool calls at `/mcp` ([`mcp`]),
//! each carried to the friend as one request. What the friend says back where it decides what
//! T3 Code links and trusts is read whole and checked first: the descriptor must name this
//! pair's own environment ([`descriptor`]), and a tool call's answer is bounded.
//!
//! # What the host can rely on
//!
//! Every `coop/t3/1` request (`Http` and `WsOpen`) carries exactly one `x-coop-auth` header,
//! set by this proxy; T3 Code cannot send its own (request headers cross by allowlist only). It
//! says how the request got in here ([`crate::wire::t3::Access`]). Paths arrive plain
//! ([`coop_policy::http::plain_path`], refused here with 400 otherwise), but the host checks
//! its routes on its own.
//!
//! # While the user hides the friend
//!
//! "Show in T3 Code" off ([`crate::store::GuestData::hidden`]): the friend's host is told so it
//! withdraws ports and tunnels, and this proxy itself answers T3 Code with an empty environment
//! ([`hidden`]) rather than forwarding. That way hiding drops T3 Code's cached projects and chats
//! at once even while the friend is offline or running an older Co-op build, and agents' calls
//! are refused locally without revoking the link. No new agent link is made meanwhile ([`link`]).
//!
//! # Once they are no friend any more
//!
//! T3 Code keeps a saved environment, with its projects and chats, until the user removes it
//! there; nothing else can. So while it may keep one of someone who is no friend any more (I
//! removed them, or they me), it gets the same empty environment at the same address, by the
//! client token it has ([`kept`]). That proxy never reaches them ([`State::shown_in_t3`], and its
//! peer is offline for good). Added again, they get their port back but not the token: T3 Code
//! asks the user to confirm them anew.
//!
//! The node runs [`serve`] once per friend for as long as they are a friend, and once per
//! [`kept`] environment. Dropping it (removal, shutdown) ends everything it started: idle
//! connections close, sockets close with 1001, request bodies still uploading are reset.

mod auth;
mod descriptor;
mod forward;
mod hidden;
mod link;
mod mcp;
mod sign_in;
mod socket;

use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use coop_policy::Identity;
use coop_policy::http::plain_path;
use iroh::EndpointId;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::peers::PeerHandle;
use crate::store::{self, Store};
use crate::wire::t3::Access;

pub(crate) use auth::{offer_pairing, pair_link};
pub(crate) use link::{held_links, keep_linked, relink};

/// The agent link's sign-in routes ([`sign_in`]).
const AGENT_SIGN_IN: &str = "/oauth/mcp/";
/// Where friends' environments listen: below the ephemeral ports macOS and Windows hand out
/// (49152 up), so no outgoing connection holds one when the app starts.
const PORTS: Range<u16> = 41000..49000;
/// How many of a pair's own ports ([`preferred_ports`]) are tried before the OS picks one.
const PORT_CANDIDATES: u16 = 16;
/// First wait before binding the friend's port again; doubles up to [`MAX_BIND_RETRY`].
const MIN_BIND_RETRY: Duration = Duration::from_secs(1);
const MAX_BIND_RETRY: Duration = Duration::from_secs(30);

pub struct GuestContext {
    pub peer: PeerHandle,
    pub store: Store,
    /// This node's own id.
    pub local_id: EndpointId,
}

/// The id of the friend `host`'s environment as it appears on `guest`: what the host's proxy
/// names it for this pair ([`Identity`]), and the only id the guest proxy lets it answer as.
pub(crate) fn environment_id(host: &EndpointId, guest: &EndpointId) -> String {
    Identity::new(host.as_bytes(), guest.as_bytes(), "").environment_id
}

/// Whose environment T3 Code may still keep though they are no friend (any more).
pub(crate) fn kept(state: &store::State) -> impl Iterator<Item = EndpointId> + '_ {
    let ids = state.friends.keys().chain(state.removed_guests.keys());
    ids.copied().filter(|id| {
        let paired =
            |guest: &store::GuestData| guest.port.is_some() && !guest.client_tokens.is_empty();
        !state.is_friend(id) && state.guest(id).is_some_and(paired)
    })
}

/// One friend's proxy, shared by its handlers.
struct Proxy {
    peer: PeerHandle,
    store: Store,
    /// The friend's environment as it must describe itself ([`environment_id`]).
    environment_id: String,
    /// Where it listens.
    port: u16,
    tickets: auth::Tickets,
    sign_ins: sign_in::SignIns,
    sessions: mcp::Sessions,
    stopping: Stopping,
}

type Shared = State<Arc<Proxy>>;

/// Tells what the proxy started that it is over: fires once [`serve`]'s future is dropped.
#[derive(Clone)]
struct Stopping(watch::Receiver<()>);

impl Stopping {
    /// The signal, and the sender whose drop fires it.
    fn new() -> (watch::Sender<()>, Self) {
        let (sender, receiver) = watch::channel(());
        (sender, Self(receiver))
    }

    fn stopped(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut receiver = self.0.clone();
        // Nothing is ever sent: this returns once the sender is gone.
        async move { while receiver.changed().await.is_ok() {} }
    }
}

pub async fn serve(ctx: GuestContext) -> anyhow::Result<()> {
    let listener = bind(&ctx).await;
    let (_running, stopping) = Stopping::new();
    let shutdown = stopping.stopped();
    let proxy = Arc::new(Proxy {
        environment_id: environment_id(&ctx.peer.id(), &ctx.local_id),
        peer: ctx.peer,
        store: ctx.store,
        port: listener.local_addr()?.port(),
        tickets: auth::Tickets::default(),
        sign_ins: sign_in::SignIns::default(),
        sessions: mcp::Sessions::default(),
        stopping,
    });
    let app = Router::new()
        .route("/oauth/token", post(auth::token))
        .route("/api/auth/websocket-ticket/{use}", post(auth::ticket))
        .route("/oauth/mcp/register", post(sign_in::register))
        .route("/oauth/mcp/decision", post(sign_in::decision))
        .route("/oauth/mcp/token", post(sign_in::token))
        .route("/oauth/mcp/revoke", post(sign_in::revoke))
        .fallback(relay)
        .layer(middleware::from_fn(plain_path_only))
        .layer(middleware::from_fn(agents_from_t3_only))
        .layer(middleware::from_fn(local_host_only))
        .with_state(proxy);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

/// Listens on the friend's persisted port, assigning and persisting one the first time. While
/// the port is taken (another app, a slow restart) it keeps trying, backing off: T3 Code keeps
/// the environment at that address and takes it back at no other.
async fn bind(ctx: &GuestContext) -> TcpListener {
    let mut retry = MIN_BIND_RETRY;
    loop {
        match try_bind(ctx).await {
            Ok(listener) => return listener,
            Err(error) => {
                tracing::warn!("guest proxy not listening, retrying in {retry:?}: {error:#}")
            }
        }
        tokio::time::sleep(retry).await;
        retry = (retry * 2).min(MAX_BIND_RETRY);
    }
}

async fn try_bind(ctx: &GuestContext) -> anyhow::Result<TcpListener> {
    let id = ctx.peer.id();
    let (saved, others): (_, Vec<u16>) = ctx.store.read(|state| {
        let friends = state.friends.iter().map(|(id, friend)| (id, &friend.guest));
        let ports = friends
            .chain(&state.removed_guests)
            .filter_map(|(of, guest)| Some((of, guest.port?)));
        // A friend's current port comes first, the one from before they were removed after it.
        let (theirs, others): (Vec<_>, Vec<_>) = ports.partition(|(of, _)| **of == id);
        (
            theirs.first().map(|(_, port)| *port),
            others.into_iter().map(|(_, port)| port).collect(),
        )
    });
    let listener = match saved {
        Some(port) => listen(port)
            .await
            .with_context(|| format!("listening on :{port} for {}", id.fmt_short()))?,
        None => listen_anew(&environment_id(&id, &ctx.local_id), &others).await?,
    };
    let port = listener.local_addr()?.port();
    ctx.store.update(|state| {
        if let Some(friend) = state.friends.get_mut(&id) {
            friend.guest.port = Some(port);
            state.removed_guests.remove(&id);
        }
    })?;
    Ok(listener)
}

/// Listens on the best port free for `environment_id` that is none of `others`.
async fn listen_anew(environment_id: &str, others: &[u16]) -> anyhow::Result<TcpListener> {
    for port in preferred_ports(environment_id).filter(|port| !others.contains(port)) {
        if let Ok(listener) = listen(port).await {
            return Ok(listener);
        }
    }
    listen(0).await.context("listening on any port")
}

async fn listen(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await
}

/// The ports the environment `environment_id` would rather listen on, best first: derived from
/// the pair alone, so they are the same even after this app's data is lost.
fn preferred_ports(environment_id: &str) -> impl Iterator<Item = u16> {
    let span = PORTS.end - PORTS.start;
    let hash = Sha256::digest(environment_id.as_bytes());
    let first = u16::from_be_bytes([hash[0], hash[1]]) % span;
    (0..PORT_CANDIDATES).map(move |i| PORTS.start + (first + i) % span)
}

impl Proxy {
    /// Whether T3 Code gets an empty environment ([`store::State::shown_in_t3`]).
    pub(super) fn is_hidden(&self) -> bool {
        let id = self.peer.id();
        self.store.read(|state| !state.shown_in_t3(&id))
    }

    /// The label of the empty environment (never empty).
    pub(super) fn hidden_label(&self) -> String {
        let id = self.peer.id();
        let label = self.store.read(|state| {
            let label = state.host_labels.get(&id);
            let name = || state.friends.get(&id).map(|friend| &friend.name);
            label.or_else(name).cloned().unwrap_or_default()
        });
        let trimmed = label.trim();
        let non_empty = if trimmed.is_empty() {
            "Co-op friend"
        } else {
            trimmed
        };
        non_empty.chars().take(descriptor::MAX_LABEL).collect()
    }
}

/// Everything T3 Code asks that the proxy does not answer itself goes to the friend: sockets
/// as sockets, the rest as plain requests. Unless they are shown ([`Proxy::is_hidden`]), this
/// proxy answers with an empty environment itself.
async fn relay(
    State(proxy): Shared,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let access = match proxy.admit(&parts, upgrade.is_ok()) {
        Ok(access) => access,
        Err(refusal) => return refusal.into_response(),
    };
    if proxy.is_hidden() {
        return match upgrade {
            Ok(upgrade) => hidden::websocket(&proxy, upgrade, &parts).await,
            Err(_) if access == Access::Link => hidden::mcp(),
            Err(_) => hidden::http(&proxy, &parts),
        };
    }
    match upgrade {
        Ok(upgrade) => socket::open(&proxy, access, upgrade, &parts).await,
        Err(_) if access == Access::Link => mcp::serve(&proxy, parts, body).await,
        Err(_) if access == Access::Public => descriptor::serve(&proxy, parts).await,
        Err(_) => forward::http(&proxy, access, parts, body).await,
    }
}

/// The agent link's routes (`/oauth/mcp/*`, `/mcp`) are T3 Code's server's, which sends no
/// `Origin`; a web page always does, so one is refused, and these routes answer no CORS
/// preflight and carry no CORS headers.
async fn agents_from_t3_only(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path != auth::MCP && !path.starts_with(AGENT_SIGN_IN) {
        return cors(req, next).await;
    }
    if req.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

/// Web pages can reach 127.0.0.1 too, through DNS rebinding; only requests addressed to this
/// computer by name are T3 Code's.
async fn local_host_only(req: Request, next: Next) -> Response {
    let local = req
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok()?.parse::<Authority>().ok())
        .is_some_and(|authority| is_local_host(authority.host()));
    if !local {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

fn is_local_host(host: &str) -> bool {
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|local| host.eq_ignore_ascii_case(local))
}

/// T3 Code never sends a path a server would normalise. Such a path is refused before anything
/// routes or authenticates on it, so the path checked here is the one the friend serves.
async fn plain_path_only(req: Request, next: Next) -> Response {
    if !plain_path(req.uri().path()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    next.run(req).await
}

/// The renderer runs at `t3code://app` (`t3code-dev://app` in development) and gets CORS. A web
/// page gets none, so it can read nothing back, not even the descriptor naming the friend.
async fn cors(req: Request, next: Next) -> Response {
    if auth::from_web_page(req.headers()) {
        return next.run(req).await;
    }
    let mut res = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let set = |headers: &mut HeaderMap, name: &'static str, value: &'static str| {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    };
    let headers = res.headers_mut();
    set(headers, "access-control-allow-origin", "*");
    set(
        headers,
        "access-control-allow-methods",
        "GET, POST, OPTIONS",
    );
    set(
        headers,
        "access-control-allow-headers",
        "authorization, b3, traceparent, content-type, dpop, x-t3-orchestration-protocol",
    );
    set(headers, "access-control-max-age", "600");
    res
}

/// Whether the body is declared JSON, as T3 Code's server sends it. A web page can post other
/// types without asking first.
fn json_body(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_json)
}

/// Whether `content_type` is `application/json`, parameters aside.
fn is_json(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or_default();
    essence.trim().eq_ignore_ascii_case("application/json")
}

/// What T3 Code's connection supervisor backs off from and retries.
fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "This friend's environment is not reachable right now.",
    )
        .into_response()
}

/// The friend answered with something that cannot go on to T3 Code; it retries this too.
fn bad_gateway(why: &'static str) -> Response {
    (StatusCode::BAD_GATEWAY, why).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_prefers_its_own_ports_below_the_ephemeral_range() {
        let ports: Vec<u16> = preferred_ports("coop-0123").collect();
        assert_eq!(ports, preferred_ports("coop-0123").collect::<Vec<_>>());
        assert_eq!(ports.len(), usize::from(PORT_CANDIDATES));
        assert!(ports.iter().all(|port| PORTS.contains(port)), "{ports:?}");
        let distinct: std::collections::BTreeSet<_> = ports.iter().collect();
        assert_eq!(distinct.len(), ports.len());
        assert_ne!(
            preferred_ports("coop-4567").next(),
            ports.first().copied(),
            "another pair, another port"
        );
    }

    #[test]
    fn local_hosts_are_named_with_or_without_a_port() {
        let local = |host: &str| {
            host.parse::<Authority>()
                .is_ok_and(|authority| is_local_host(authority.host()))
        };
        for host in [
            "localhost",
            "LocalHost:1",
            "127.0.0.1:80",
            "[::1]",
            "[::1]:41000",
        ] {
            assert!(local(host), "{host}");
        }
        for host in [
            "evil.example",
            "localhost.evil.example:1",
            "127.0.0.2",
            "[::2]:1",
        ] {
            assert!(!local(host), "{host}");
        }
    }
}
