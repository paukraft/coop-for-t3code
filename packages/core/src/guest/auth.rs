//! The proxy's own credentials towards T3 Code, never sent to the friend: a one-time pairing
//! code, the client token it buys (stored hashed per friend) and tickets for what cannot send
//! a header (WebSockets, media). Refusals are T3's own `auth_invalid`, so T3 Code reads them
//! as it would its server's: renew once, then ask to pair again.
//!
//! T3 Code's server, linked for its agents, holds a token of its own ([`super::sign_in`]).
//! [`Proxy::admit`] keeps the two apart: the link token opens `/mcp` and nothing else, the
//! client token and its tickets open everything but `/mcp`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::Json;
use axum::extract::{Form, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{TimeDelta, Utc};
use iroh::EndpointId;
use serde::Deserialize;
use serde_json::json;

use super::{Proxy, Shared, unavailable};
use crate::secret::{digest, random_token};
use crate::store::{AgentLinkStatus, ClientToken, GuestData, PairingCode, Store};
use crate::t3local;
use crate::wire::control::PeerState;
use crate::wire::t3::Access;

const PAIRING_TTL: TimeDelta = TimeDelta::minutes(15);
const TICKET_TTL: Duration = Duration::from_secs(5 * 60);
/// Ten years: the proxy's tokens never make T3 Code re-pair.
pub(super) const CLIENT_TOKEN_TTL_SECS: i64 = 10 * 365 * 24 * 3600;
/// The `subject_token_type` with which T3 Code renews a session by its own access token.
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
/// The query parameter a ticket rides in.
pub(super) const TICKET_PARAM: &str = "wsTicket";
/// Answered by the friend without credentials: T3 Code reads it before pairing and before every
/// reconnect.
pub(super) const DESCRIPTOR: &str = "/.well-known/t3/environment";
/// `GET`/`HEAD`: the signed token in the path is the credential, checked by T3 on the host.
const ASSET_ROUTE: &str = "/api/assets/";
/// `POST`: likewise.
const ATTACHMENT_UPLOAD_ROUTE: &str = "/api/attachments/upload/";
/// The RPC socket, opened by an RPC ticket.
const RPC_SOCKET: &str = "/ws";
/// Where T3 takes a media ticket (`authenticateMediaRequest`, and the dictation socket).
const MEDIA_ROUTES: &[&str] = &["/api/device-hub/", "/api/preview-stream/"];
const VOICE_SOCKET: &str = "/ws/voice";
/// Agent tool calls ([`super::mcp`]), by the link token only.
pub(super) const MCP: &str = "/mcp";

/// Mints `friend`'s pairing code and returns the deep link that redeems it.
pub(crate) fn pair_link(store: &Store, friend: &EndpointId) -> anyhow::Result<String> {
    store
        .update(|state| mint(&mut state.friends.get_mut(friend)?.guest))?
        .with_context(|| {
            format!(
                "{} is not a friend or their environment is not listening yet",
                friend.fmt_short()
            )
        })
}

/// [`pair_link`] for the app to open by itself, once ([`GuestData::pairing_offered`]) while they
/// are online (`remote`, what they tell me), I do not hide them and this machine's T3 Code is
/// connected: once ever per friend when they first share something T3 Code shows (a project, or
/// a live session of theirs I am in) and T3 Code does not have them yet, and once more each
/// time T3 Code turns out to hold a dead credential for them ([`GuestData::dead_credential`]),
/// which pairing again replaces in the connection T3 Code keeps. `None` otherwise. T3 Code
/// still asks the user to confirm.
pub(crate) fn offer_pairing(
    store: &Store,
    friend: &EndpointId,
    remote: Option<&PeerState>,
    t3_connected: bool,
) -> anyhow::Result<Option<String>> {
    let shares = remote.is_some_and(|remote| {
        !remote.projects.is_empty() || remote.sessions.iter().any(|session| session.live)
    });
    let wanted = |guest: &GuestData| {
        let due = guest.dead_credential || shares && guest.client_tokens.is_empty();
        due && remote.is_some()
            && t3_connected
            && !guest.pairing_offered
            && !guest.hidden
            && guest.port.is_some()
    };
    // Read first: most calls offer nothing, and an update that changes nothing writes nothing.
    if !store.read(|state| state.friends.get(friend).is_some_and(|f| wanted(&f.guest))) {
        return Ok(None);
    }
    store.update(|state| {
        let guest = &mut state.friends.get_mut(friend)?.guest;
        if !wanted(guest) {
            return None;
        }
        guest.pairing_offered = true;
        mint(guest)
    })
}

/// A new pairing code for `guest`, replacing any earlier one, and its deep link; `None` until
/// their environment listens.
fn mint(guest: &mut GuestData) -> Option<String> {
    let port = guest.port?;
    let code = random_token();
    guest.pairing = Some(PairingCode {
        code_sha256: digest(&code),
        expires_at: Utc::now() + PAIRING_TTL,
    });
    Some(t3local::pair_link(port, &code))
}

/// Why a request was refused, as T3's `EnvironmentAuthInvalidError` (401).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    Missing,
    Invalid,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let reason = match self {
            Refusal::Missing => "missing_credential",
            Refusal::Invalid => "invalid_credential",
        };
        let body = json!({
            "_tag": "EnvironmentAuthInvalidError",
            "code": "auth_invalid",
            "reason": reason,
            "traceId": "coop-guest-proxy",
        });
        (StatusCode::UNAUTHORIZED, Json(body)).into_response()
    }
}

/// What a ticket opens, as T3 Code names it when it asks for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum TicketUse {
    /// The RPC socket (`/ws`): one socket per ticket.
    Rpc,
    /// The media routes (device and preview streams, dictation): many requests per ticket.
    Media,
}

#[derive(Debug, Default)]
pub(super) struct Tickets(Mutex<HashMap<String, (TicketUse, Instant)>>);

impl Tickets {
    fn issue(&self, opens: TicketUse) -> String {
        let ticket = random_token();
        let now = Instant::now();
        let mut tickets = self.0.lock().unwrap();
        tickets.retain(|_, (_, expires)| *expires > now);
        tickets.insert(ticket.clone(), (opens, now + TICKET_TTL));
        ticket
    }

    fn check(&self, ticket: &str, opens: TicketUse) -> bool {
        let mut tickets = self.0.lock().unwrap();
        let valid = tickets
            .get(ticket)
            .is_some_and(|(issued_for, expires)| *issued_for == opens && *expires > Instant::now());
        if valid && opens == TicketUse::Rpc {
            tickets.remove(ticket);
        }
        valid
    }
}

impl Proxy {
    /// Whether and how T3 Code may make this request: by client token, by ticket where T3
    /// takes one, or without either for the descriptor and URL-token routes, never as a socket.
    /// Its server's agents come in by the link token, which opens `/mcp` alone; nothing else
    /// opens `/mcp`.
    pub(super) fn admit(&self, parts: &Parts, upgrade: bool) -> Result<Access, Refusal> {
        let path = parts.uri.path();
        if parts.headers.contains_key(header::AUTHORIZATION) {
            let presented = bearer(&parts.headers);
            let credential = presented.and_then(|token| self.credential(token));
            if presented.is_some() && credential.is_none() && path != MCP {
                self.refused(&parts.headers);
            }
            return match credential {
                Some(Access::Client) if path != MCP => Ok(Access::Client),
                Some(Access::Link) if path == MCP && !upgrade => Ok(Access::Link),
                _ => Err(Refusal::Invalid),
            };
        }
        let ticket = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .find(|(name, _)| name == TICKET_PARAM);
        if let Some((_, ticket)) = ticket {
            let opens = ticket_use(path).ok_or(Refusal::Invalid)?;
            return self
                .tickets
                .check(&ticket, opens)
                .then_some(Access::Client)
                .ok_or(Refusal::Invalid);
        }
        let method = &parts.method;
        let get = method == Method::GET;
        match path {
            _ if upgrade => Err(Refusal::Missing),
            DESCRIPTOR if get => Ok(Access::Public),
            _ if path.starts_with(ASSET_ROUTE) && (get || method == Method::HEAD) => {
                Ok(Access::UrlToken)
            }
            _ if path.starts_with(ATTACHMENT_UPLOAD_ROUTE) && method == Method::POST => {
                Ok(Access::UrlToken)
            }
            _ => Err(Refusal::Missing),
        }
    }

    /// Whether the request carries the client token T3 Code was issued; one that is none of the
    /// proxy's is [`Self::refused`].
    fn client_authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = bearer(headers) else {
            return false;
        };
        let credential = self.credential(token);
        if credential.is_none() {
            self.refused(headers);
        }
        credential == Some(Access::Client)
    }

    /// The request presented a credential that is none of the proxy's. From T3 Code's app, that
    /// is a connection to the friend it keeps whose credential is gone: remembered
    /// ([`GuestData::dead_credential`]), which shows the friend as not in T3 Code and has the
    /// app offer pairing again ([`offer_pairing`]). Web pages can present anything here, so
    /// what they send counts for nothing; and only the first since the last pairing counts.
    fn refused(&self, headers: &HeaderMap) {
        if from_web_page(headers) {
            return;
        }
        let id = self.peer.id();
        let due = |guest: &GuestData| !guest.dead_credential;
        // Read first: T3 Code presents it on every attempt until it pairs again.
        if !self
            .store
            .read(|state| state.friends.get(&id).is_some_and(|f| due(&f.guest)))
        {
            return;
        }
        let recorded = self.store.update(|state| {
            let guest = &mut state.friends.get_mut(&id)?.guest;
            if !due(guest) {
                return None;
            }
            guest.dead_credential = true;
            guest.pairing_offered = false;
            Some(())
        });
        match recorded {
            Ok(Some(())) => tracing::info!(
                "T3 Code holds a dead credential for {}; offering to pair again",
                id.fmt_short()
            ),
            Ok(None) => {}
            Err(error) => tracing::warn!("saving a dead credential: {error:#}"),
        }
    }

    /// Which of the proxy's tokens `token` is: T3 Code's client token ([`Access::Client`]) or
    /// its server's link token ([`Access::Link`]), which counts only once the link is made (not
    /// while an attempt that issued it may still fail).
    fn credential(&self, token: &str) -> Option<Access> {
        let presented = digest(token);
        let id = self.peer.id();
        self.store.read(|state| {
            let guest = state.guest(&id)?;
            let is = |issued: &ClientToken| issued.token_sha256 == presented;
            if guest.client_tokens.iter().any(is) {
                Some(Access::Client)
            } else if guest.agent_link.status == AgentLinkStatus::Linked
                && guest.agent_link.token.as_ref().is_some_and(is)
            {
                Some(Access::Link)
            } else {
                None
            }
        })
    }

    /// The scopes the friend grants us, as OAuth's space-separated `scope`, and the exact
    /// `permissions`; `None` while they are offline or grant nothing (unless they are not shown, in
    /// which case this proxy serves an empty read-only environment).
    pub(super) fn granted(&self) -> Option<(String, Vec<String>)> {
        if self.is_hidden() {
            return Some((
                "orchestration:read".to_owned(),
                vec![
                    "orchestration:read".to_owned(),
                    "filesystem:read".to_owned(),
                ],
            ));
        }
        let state = self.peer.state();
        let state = state.borrow();
        let remote = state.remote.as_ref()?;
        (!remote.scopes.is_empty()).then(|| (remote.scopes.join(" "), remote.permissions.clone()))
    }

    /// Consumes the pairing code if it is `code` and live, and issues a client token for it,
    /// replacing the one an earlier pairing issued.
    fn redeem(&self, code: &str) -> anyhow::Result<Option<String>> {
        let id = self.peer.id();
        let presented = digest(code);
        let now = Utc::now();
        self.store.update(|state| {
            let guest = &mut state.friends.get_mut(&id)?.guest;
            let pairing = guest.pairing.as_ref()?;
            if pairing.code_sha256 != presented || pairing.expires_at <= now {
                return None;
            }
            guest.pairing = None;
            guest.dead_credential = false;
            let token = random_token();
            guest.client_tokens = vec![ClientToken {
                token_sha256: digest(&token),
                issued_at: now,
            }];
            Some(token)
        })
    }
}

/// The ticket a route takes, if any.
fn ticket_use(path: &str) -> Option<TicketUse> {
    if path == RPC_SOCKET {
        Some(TicketUse::Rpc)
    } else if path == VOICE_SOCKET || MEDIA_ROUTES.iter().any(|route| path.starts_with(route)) {
        Some(TicketUse::Media)
    } else {
        None
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenRequest {
    subject_token: String,
    subject_token_type: Option<String>,
}

/// `POST /oauth/token`: T3 Code redeems the pairing code, or renews by its access token (a
/// key-bound session does). The scope it is told is what the friend grants; while that is
/// unknown (offline) the code is kept for a retry.
pub(super) async fn token(
    State(proxy): Shared,
    headers: HeaderMap,
    Form(request): Form<TokenRequest>,
) -> Response {
    let Some((scope, permissions)) = proxy.granted() else {
        return unavailable();
    };
    let token = if request.subject_token_type.as_deref() == Some(ACCESS_TOKEN_TYPE) {
        // The proxy's tokens do not expire: a renewal gets the same one back.
        match proxy.credential(&request.subject_token) {
            Some(Access::Client) => Some(request.subject_token),
            Some(_) => None,
            None => {
                proxy.refused(&headers);
                None
            }
        }
    } else {
        match proxy.redeem(&request.subject_token) {
            Ok(token) => {
                if token.is_some() {
                    tracing::info!("T3 Code paired with {}", proxy.peer.id().fmt_short());
                }
                token
            }
            Err(error) => {
                tracing::warn!("saving a client token: {error:#}");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    };
    let Some(token) = token else {
        return Refusal::Invalid.into_response();
    };
    Json(json!({
        "access_token": token,
        "issued_token_type": ACCESS_TOKEN_TYPE,
        "token_type": "Bearer",
        "expires_in": CLIENT_TOKEN_TTL_SECS,
        "scope": scope,
        "permissions": permissions,
    }))
    .into_response()
}

/// `POST /api/auth/websocket-ticket/{use}`: the proxy's own tickets; asking never reaches the
/// friend.
pub(super) async fn ticket(
    State(proxy): Shared,
    Path(opens): Path<TicketUse>,
    headers: HeaderMap,
) -> Response {
    if !proxy.client_authorized(&headers) {
        return Refusal::Invalid.into_response();
    }
    let expires_at = Utc::now() + TICKET_TTL;
    Json(json!({
        "ticket": proxy.tickets.issue(opens),
        "expiresAt": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }))
    .into_response()
}

/// Whether a web page sent the request: browsers name its `http(s)` origin (or `null`), T3 Code's
/// app its own scheme's (`t3code://app`), its server none.
pub(super) fn from_web_page(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    let origin = origin.to_str().unwrap_or("null").to_ascii_lowercase();
    origin == "null" || origin.starts_with("http://") || origin.starts_with("https://")
}

/// The presented token. T3 Code sends its client token as `DPoP <token>` when it holds a proof
/// key.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("DPoP "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_pages_are_told_by_their_origin() {
        let from = |origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, origin.parse().unwrap());
            }
            from_web_page(&headers)
        };
        for page in ["https://evil.example", "HTTP://localhost:5173", "null"] {
            assert!(from(Some(page)), "{page}");
        }
        for app in [None, Some("t3code://app"), Some("t3code-dev://app")] {
            assert!(!from(app), "{app:?}");
        }
    }

    #[test]
    fn the_token_is_read_from_bearer_and_dpop_authorization() {
        let token_in = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, value.parse().unwrap());
            bearer(&headers).map(str::to_owned)
        };
        assert_eq!(token_in("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(token_in("DPoP abc").as_deref(), Some("abc"));
        assert_eq!(token_in("Basic abc"), None);
    }

    #[test]
    fn a_ticket_opens_only_what_it_was_issued_for() {
        let tickets = Tickets::default();
        let rpc = tickets.issue(TicketUse::Rpc);
        assert!(!tickets.check(&rpc, TicketUse::Media));
        assert!(tickets.check(&rpc, TicketUse::Rpc));
        assert!(
            !tickets.check(&rpc, TicketUse::Rpc),
            "one socket per RPC ticket"
        );

        let media = tickets.issue(TicketUse::Media);
        assert!(!tickets.check(&media, TicketUse::Rpc));
        assert!(tickets.check(&media, TicketUse::Media));
        assert!(
            tickets.check(&media, TicketUse::Media),
            "a stream makes many requests"
        );
        assert!(!tickets.check("forged", TicketUse::Media));
    }

    #[test]
    fn tickets_are_taken_only_where_t3_takes_them() {
        assert_eq!(ticket_use("/ws"), Some(TicketUse::Rpc));
        for media in [
            "/ws/voice",
            "/api/device-hub/devices",
            "/api/preview-stream/frames",
            "/api/preview-stream/upload",
        ] {
            assert_eq!(ticket_use(media), Some(TicketUse::Media), "{media}");
        }
        for other in [
            "/ws/other",
            "/api/orchestration/shell",
            "/api/assets/t/a.png",
            "/api/device-hub",
            "/.well-known/t3/environment",
        ] {
            assert_eq!(ticket_use(other), None, "{other}");
        }
    }

    #[test]
    fn pairing_is_offered_once_while_they_share_and_t3_code_lacks_them_or_holds_a_dead_one() {
        use crate::store::Friend;
        use crate::wire::control::SessionInfo;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let max = iroh::SecretKey::generate().public();
        let mut friend = Friend::new("Max".into(), Utc::now());
        friend.guest.port = Some(41000);
        store
            .update(|state| state.friends.insert(max, friend))
            .unwrap();
        let project = PeerState {
            projects: vec!["cool-game".into()],
            ..PeerState::default()
        };
        let session = |live| PeerState {
            sessions: vec![SessionInfo {
                id: "jam".into(),
                name: "Jam".into(),
                live,
                live_since: None,
            }],
            ..PeerState::default()
        };
        let offer = |remote: Option<&PeerState>, t3_connected| {
            offer_pairing(&store, &max, remote, t3_connected).unwrap()
        };
        let set = |change: fn(&mut GuestData)| {
            store
                .update(|state| change(&mut state.friends.get_mut(&max).unwrap().guest))
                .unwrap();
        };

        assert_eq!(offer(None, true), None, "offline");
        assert_eq!(
            offer(Some(&PeerState::default()), true),
            None,
            "nothing shared"
        );
        assert_eq!(offer(Some(&session(false)), true), None, "an ended session");
        assert_eq!(offer(Some(&project), false), None, "T3 Code not connected");
        set(|guest| guest.hidden = true);
        assert_eq!(offer(Some(&project), true), None, "hidden");
        set(|guest| {
            guest.hidden = false;
            guest.client_tokens.push(ClientToken::default());
        });
        assert_eq!(offer(Some(&project), true), None, "in T3 Code already");
        set(|guest| guest.client_tokens.clear());
        assert!(!store.read(|state| state.friends[&max].guest.pairing_offered));

        let link = offer(Some(&session(true)), true).expect("a live session of theirs");
        assert!(link.starts_with("t3code://pair"), "{link}");
        let guest = store.read(|state| state.friends[&max].guest.clone());
        assert!(guest.pairing_offered && guest.pairing.is_some());
        assert_eq!(offer(Some(&project), true), None, "once ever");
        let reopened = Store::open(dir.path()).unwrap();
        assert!(reopened.read(|state| state.friends[&max].guest.pairing_offered));
        assert!(
            pair_link(&store, &max).is_ok(),
            "by hand, as often as asked"
        );

        // T3 Code turns out to keep a dead credential for them: offered once more, whatever
        // they share, while they are online.
        set(|guest| {
            guest.client_tokens.push(ClientToken::default());
            guest.dead_credential = true;
            guest.pairing_offered = false;
        });
        assert_eq!(offer(None, true), None, "offline");
        let nothing = PeerState::default();
        assert!(offer(Some(&nothing), true).is_some(), "a repair");
        assert_eq!(offer(Some(&nothing), true), None, "once");
    }
}
