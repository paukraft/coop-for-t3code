//! The agent link's sign-in: when `t3 environment link` links the friend's
//! environment into the local T3 Code server, that server signs in here as it would at T3's own
//! `/oauth/mcp/*` (`McpOAuth.ts`, `PeerLinks.ts`). Answered here, never forwarded: a sign-in
//! relayed to the friend would hand the local server the friend's own agent access.
//!
//! `register` (201) → `decision` with the pairing code of the link attempt in progress
//! ([`begin`]) → `token` (PKCE S256) buys the link token, stored hashed per friend beside, never
//! in place of, T3 Code's client token; `revoke` ends it. Statuses and error bodies are those T3
//! Code's server decodes. A token is issued once per attempt, and only while that attempt is the
//! one in progress: an authorization code that outlives its attempt buys nothing, nor does a
//! sign-in replace the token of a link that works. Registered clients and authorization codes
//! live in memory for minutes and are not persisted: a sign-in is one CLI run of a few seconds,
//! and one cut short by a restart is simply linked again.
//!
//! These routes are T3 Code's server's alone: [`super::agents_from_t3_only`] keeps web pages
//! out, and the bodies must be what it sends (JSON, or a form for `token` and `revoke`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Form, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{TimeDelta, Utc};
use iroh::EndpointId;
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::auth::{CLIENT_TOKEN_TTL_SECS, MCP};
use super::{Proxy, Shared, is_local_host, json_body, unavailable};
use crate::secret::{digest, random_token};
use crate::store::{AgentLinkStatus, ClientToken, PairingCode, Store};

/// A link pairing code is redeemed by the CLI run it was minted for, seconds later.
const PAIRING_TTL: TimeDelta = TimeDelta::minutes(2);
/// A registration is used by the decision and token requests right after it.
const CLIENT_TTL: Duration = Duration::from_secs(10 * 60);
/// T3's `AUTHORIZATION_CODE_TTL_MS`.
const CODE_TTL: Duration = Duration::from_secs(60);
/// Registrations and authorization codes kept at once; the oldest give way.
const MAX_PENDING: usize = 16;
/// The name T3 gives a client that sends none.
const DEFAULT_CLIENT_NAME: &str = "MCP client";
/// T3's limit on redirect URIs per client.
const MAX_REDIRECT_URIS: usize = 10;

/// A link attempt begun.
pub(super) struct Begun {
    pub(super) attempt: String,
    /// The pairing code only its sign-in may redeem.
    pub(super) code: String,
}

/// Starts a link attempt for `friend`, replacing any earlier attempt and its token. From here on
/// T3 Code may hold a link to the friend's environment.
pub(super) fn begin(store: &Store, friend: &EndpointId) -> anyhow::Result<Begun> {
    let code = random_token();
    let attempt = random_token();
    let pairing = PairingCode {
        code_sha256: digest(&code),
        expires_at: Utc::now() + PAIRING_TTL,
    };
    store
        .update(|state| {
            let link = &mut state.friends.get_mut(friend)?.guest.agent_link;
            link.attempt = Some(attempt.clone());
            link.pairing = Some(pairing);
            link.token = None;
            link.held = true;
            Some(())
        })?
        .with_context(|| format!("{} is not a friend", friend.fmt_short()))?;
    Ok(Begun { attempt, code })
}

/// Sign-ins in progress.
#[derive(Debug, Default)]
pub(super) struct SignIns {
    /// Redirect URIs by client id.
    clients: Pending<Vec<String>>,
    /// What each authorization code was issued for.
    codes: Pending<Grant>,
}

/// What an authorization code is bound to.
#[derive(Debug, Clone)]
struct Grant {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    resource: String,
    /// The link attempt whose pairing code approved it.
    attempt: String,
}

/// Short-lived entries, at most [`MAX_PENDING`].
#[derive(Debug)]
struct Pending<T>(Mutex<HashMap<String, (T, Instant)>>);

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T: Clone> Pending<T> {
    fn insert(&self, key: String, value: T, ttl: Duration) {
        let now = Instant::now();
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, (_, expires)| *expires > now);
        if entries.len() >= MAX_PENDING {
            let oldest = entries
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(key, _)| key.clone());
            entries.remove(&oldest.expect("a full map has an oldest entry"));
        }
        entries.insert(key, (value, now + ttl));
    }

    fn get(&self, key: &str) -> Option<T> {
        let entries = self.0.lock().unwrap();
        let (value, expires) = entries.get(key)?;
        (*expires > Instant::now()).then(|| value.clone())
    }

    /// Removes the entry, live or not: a code is spent by its first presentation.
    fn take(&self, key: &str) -> Option<T> {
        let (value, expires) = self.0.lock().unwrap().remove(key)?;
        (expires > Instant::now()).then_some(value)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Registration {
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

/// `POST /oauth/mcp/register`.
pub(super) async fn register(State(proxy): Shared, headers: HeaderMap, body: Bytes) -> Response {
    if !json_body(&headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(registration) = serde_json::from_slice::<Registration>(&body) else {
        return oauth_error("invalid_client_metadata", "Expected JSON client metadata.");
    };
    let uris = registration.redirect_uris;
    if uris.is_empty()
        || uris.len() > MAX_REDIRECT_URIS
        || !uris.iter().all(|uri| redirectable(uri))
    {
        return oauth_error(
            "invalid_redirect_uri",
            "Redirect URIs must be https, or http on this computer.",
        );
    }
    let client_name = registration
        .client_name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_NAME.to_owned());
    let client_id = random_token();
    proxy
        .sign_ins
        .clients
        .insert(client_id.clone(), uris.clone(), CLIENT_TTL);
    let registered = json!({
        "client_id": client_id,
        "client_name": client_name,
        "redirect_uris": uris,
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    (StatusCode::CREATED, Json(registered)).into_response()
}

/// Where an authorization may be sent back to, as T3 allows: `https:`, or `http:` on this
/// computer; no fragment, no credentials.
fn redirectable(uri: &str) -> bool {
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    let scheme_ok = match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(is_local_host),
        _ => false,
    };
    scheme_ok && url.fragment().is_none() && url.username().is_empty() && url.password().is_none()
}

#[derive(Debug, Deserialize)]
pub(super) struct DecisionRequest {
    authorization: Authorization,
    decision: Decision,
}

#[derive(Debug, Deserialize)]
struct Authorization {
    response_type: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    state: String,
    resource: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "_tag")]
enum Decision {
    #[serde(rename = "pairing-code")]
    PairingCode { code: String },
    #[serde(other)]
    Other,
}

/// `POST /oauth/mcp/decision`: approves with a link pairing code only. The code is spent last,
/// so a request refused for anything else leaves it for a correct one.
pub(super) async fn decision(State(proxy): Shared, headers: HeaderMap, body: Bytes) -> Response {
    if !json_body(&headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(DecisionRequest {
        authorization,
        decision,
    }) = serde_json::from_slice(&body)
    else {
        return approval_error("The authorization request is malformed.");
    };
    let Decision::PairingCode { code } = decision else {
        return approval_error("Only a pairing code from Co-op for T3 Code approves a link here.");
    };
    let registered = proxy.sign_ins.clients.get(&authorization.client_id);
    if !registered.is_some_and(|uris| uris.contains(&authorization.redirect_uri)) {
        return approval_error("Unknown client or redirect URI; register again.");
    }
    if authorization.response_type != "code" {
        return approval_error("Only the authorization code flow is supported.");
    }
    if authorization.code_challenge_method != "S256"
        || !pkce_challenge(&authorization.code_challenge)
    {
        return approval_error("A PKCE S256 code challenge is required.");
    }
    let resource = own_resource(proxy.port, &headers);
    let Some(resource) = resource.filter(|own| authorization.resource.as_ref() == Some(own)) else {
        return approval_error("The resource must be this environment's /mcp.");
    };
    let attempt = match proxy.redeem_link_code(&code) {
        Ok(Some(attempt)) => attempt,
        Ok(None) => {
            return approval_error("That pairing code is unknown, expired, or already used.");
        }
        Err(error) => {
            tracing::warn!("spending a link pairing code: {error:#}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let code = random_token();
    let mut redirect_to =
        Url::parse(&authorization.redirect_uri).expect("a registered redirect URI parses");
    redirect_to
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &authorization.state);
    let grant = Grant {
        client_id: authorization.client_id,
        redirect_uri: authorization.redirect_uri,
        code_challenge: authorization.code_challenge,
        resource,
        attempt,
    };
    proxy.sign_ins.codes.insert(code, grant, CODE_TTL);
    Json(json!({ "redirectTo": redirect_to.as_str() })).into_response()
}

/// This proxy's `/mcp` as named by the origin the request came in on: `localhost` or a loopback
/// address, with this proxy's port.
fn own_resource(port: u16, headers: &HeaderMap) -> Option<String> {
    let authority: Authority = headers.get(header::HOST)?.to_str().ok()?.parse().ok()?;
    let ours = is_local_host(authority.host()) && authority.port_u16() == Some(port);
    ours.then(|| format!("http://{}{MCP}", authority.as_str().to_ascii_lowercase()))
}

/// T3's challenge format: base64url SHA-256, unpadded.
fn pkce_challenge(challenge: &str) -> bool {
    challenge.len() == 43 && challenge.bytes().all(base64url)
}

/// RFC 7636's verifier format.
fn pkce_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

fn base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenRequest {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
    resource: Option<String>,
}

/// `POST /oauth/mcp/token`: the link token for an authorization code, bound to its client,
/// redirect URI, resource and PKCE challenge. The scope it is told is what the friend grants,
/// as for T3 Code's own token; while that is unknown (offline) the code is kept for a retry.
pub(super) async fn token(State(proxy): Shared, Form(request): Form<TokenRequest>) -> Response {
    if request.grant_type.as_deref() != Some("authorization_code") {
        return oauth_error(
            "unsupported_grant_type",
            "Only authorization_code is supported.",
        );
    }
    let (Some(code), Some(redirect_uri), Some(client_id), Some(verifier)) = (
        request.code,
        request.redirect_uri,
        request.client_id,
        request.code_verifier,
    ) else {
        return oauth_error(
            "invalid_request",
            "code, redirect_uri, client_id and code_verifier are required.",
        );
    };
    let Some((scope, _)) = proxy.granted() else {
        return unavailable();
    };
    let Some(grant) = proxy.sign_ins.codes.take(&code) else {
        return oauth_error(
            "invalid_grant",
            "The authorization code is unknown, expired, or already used.",
        );
    };
    let bound = grant.client_id == client_id
        && grant.redirect_uri == redirect_uri
        && request
            .resource
            .is_none_or(|resource| resource == grant.resource);
    if !bound {
        return oauth_error(
            "invalid_grant",
            "The authorization code was issued for another client, redirect URI or resource.",
        );
    }
    if !pkce_verifier(&verifier) || digest(&verifier) != grant.code_challenge {
        return oauth_error("invalid_grant", "The PKCE code verifier does not match.");
    }
    let token = match proxy.issue_link_token(&grant.attempt) {
        Ok(Some(token)) => token,
        Ok(None) => {
            return oauth_error(
                "invalid_grant",
                "The link this sign-in was for is no longer being made.",
            );
        }
        Err(error) => {
            tracing::warn!("saving a link token: {error:#}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    tracing::info!(
        "T3 Code linked {} for its agents",
        proxy.peer.id().fmt_short()
    );
    Json(json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": CLIENT_TOKEN_TTL_SECS,
        "scope": scope,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct RevokeRequest {
    token: Option<String>,
}

/// `POST /oauth/mcp/revoke`: T3 Code's server sends it when the user unlinks the friend's
/// environment there, so the link is not made again unasked. 200 whatever the token (RFC
/// 7009); only the link token is revoked here.
pub(super) async fn revoke(State(proxy): Shared, Form(request): Form<RevokeRequest>) -> Response {
    if let Some(token) = request.token
        && let Err(error) = proxy.revoke_link_token(&token)
    {
        tracing::warn!("revoking a link token: {error:#}");
    }
    StatusCode::OK.into_response()
}

impl Proxy {
    /// Consumes the link pairing code if it is `code` and live: the attempt it was minted for.
    fn redeem_link_code(&self, code: &str) -> anyhow::Result<Option<String>> {
        let id = self.peer.id();
        let presented = digest(code);
        let now = Utc::now();
        self.store.update(|state| {
            let link = &mut state.friends.get_mut(&id)?.guest.agent_link;
            let live = link.pairing.as_ref().is_some_and(|pairing| {
                pairing.code_sha256 == presented && pairing.expires_at > now
            });
            if !live {
                return None;
            }
            link.pairing = None;
            link.attempt.clone()
        })
    }

    /// Issues the link token of `attempt`, if it is the attempt in progress and has none yet.
    fn issue_link_token(&self, attempt: &str) -> anyhow::Result<Option<String>> {
        let id = self.peer.id();
        let token = random_token();
        let issued = ClientToken {
            token_sha256: digest(&token),
            issued_at: Utc::now(),
        };
        let issued = self.store.update(|state| {
            let link = &mut state.friends.get_mut(&id)?.guest.agent_link;
            let current = link.attempt.as_deref() == Some(attempt) && link.token.is_none();
            current.then(|| link.token = Some(issued))
        })?;
        Ok(issued.map(|()| token))
    }

    /// Drops the link token if it is `token`, remembering that the user removed the link.
    fn revoke_link_token(&self, token: &str) -> anyhow::Result<()> {
        let id = self.peer.id();
        let presented = digest(token);
        self.store.update(|state| {
            let Some(friend) = state.friends.get_mut(&id) else {
                return;
            };
            let link = &mut friend.guest.agent_link;
            if link
                .token
                .as_ref()
                .is_some_and(|issued| issued.token_sha256 == presented)
            {
                link.token = None;
                link.attempt = None;
                link.held = false;
                link.status = AgentLinkStatus::RemovedByUser;
                tracing::info!("T3 Code unlinked {}", id.fmt_short());
            }
        })
    }
}

/// An OAuth error as T3 Code's server decodes it from register and token (400).
fn oauth_error(error: &'static str, description: &'static str) -> Response {
    let body = json!({ "error": error, "error_description": description });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

/// T3's `AuthMcpApprovalError` (400), whose message T3 Code shows as why linking failed.
fn approval_error(message: &'static str) -> Response {
    let body = json!({ "_tag": "AuthMcpApprovalError", "message": message });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris_are_https_or_this_computer() {
        for ok in [
            "http://127.0.0.1/t3code-peer-link",
            "http://localhost:9/cb",
            "http://[::1]/cb",
            "https://example.com/cb",
        ] {
            assert!(redirectable(ok), "{ok}");
        }
        for bad in [
            "http://example.com/cb",
            "http://127.0.0.1/cb#frag",
            "http://user@127.0.0.1/cb",
            "t3code://cb",
            "not a url",
        ] {
            assert!(!redirectable(bad), "{bad}");
        }
    }

    #[test]
    fn the_resource_is_this_proxy_as_addressed() {
        let resource = |host: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            own_resource(47800, &headers)
        };
        assert_eq!(
            resource("localhost:47800").as_deref(),
            Some("http://localhost:47800/mcp")
        );
        assert_eq!(
            resource("127.0.0.1:47800").as_deref(),
            Some("http://127.0.0.1:47800/mcp")
        );
        assert_eq!(
            resource("LocalHost:47800").as_deref(),
            Some("http://localhost:47800/mcp")
        );
        for other in ["localhost:47801", "localhost", "evil.example:47800"] {
            assert_eq!(resource(other), None, "{other}");
        }
    }

    #[test]
    fn pkce_formats() {
        assert!(pkce_challenge(&digest("v")));
        assert!(!pkce_challenge("short"));
        assert!(!pkce_challenge(&format!("{}=", &digest("v")[..42])));
        assert!(pkce_verifier(&"a".repeat(43)));
        assert!(pkce_verifier(&format!("{}-._~", "a".repeat(40))));
        assert!(!pkce_verifier(&"a".repeat(42)));
        assert!(!pkce_verifier(&"a".repeat(129)));
        assert!(!pkce_verifier(&format!("{}+", "a".repeat(43))));
    }

    #[test]
    fn pending_entries_are_bounded_and_spent_once() {
        let pending = Pending::<u32>::default();
        for i in 0..MAX_PENDING as u32 + 1 {
            pending.insert(i.to_string(), i, Duration::from_secs(60 + u64::from(i)));
        }
        assert_eq!(pending.get("0"), None, "the oldest gave way");
        assert_eq!(pending.take("1"), Some(1));
        assert_eq!(pending.take("1"), None);
        pending.insert("gone".into(), 9, Duration::ZERO);
        assert_eq!(pending.get("gone"), None);
        assert_eq!(pending.take("gone"), None);
    }
}
