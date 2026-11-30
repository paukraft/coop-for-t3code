//! `POST /mcp`: the agent link's front. T3 Code's server sends its agents' tool
//! calls for the friend's environment here (`PeerMcpClient.ts`), with the link token, which
//! [`super::auth`] admits here and nowhere else.
//!
//! The MCP session (protocol 2025-06-18, stateful) is this proxy's own: `initialize` and
//! notifications are answered here, so the handshake T3 Code's server gives 3 s never waits on
//! the friend. Each `tools/call` crosses alone, as the one `coop/t3/1` request `wire::t3`
//! describes, and its answer goes back once read whole and bounded. Nothing else crosses:
//! other methods, batches and other HTTP methods are refused here as T3 refuses them.
//!
//! Statuses are what T3 Code's server acts on: 401 says the link was revoked (final), so only
//! [`super::auth`] answers it; 404 says the session is gone (it opens a new one and retries); 403
//! says linking is off there. The friend's host says none of them.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::auth::MCP;
use super::{Proxy, forward, json_body};
use crate::secret::random_token;
use crate::wire::t3::{Access, MAX_MCP_REQUEST};

/// The protocol T3 Code's server speaks to linked environments.
const PROTOCOL_VERSION: &str = "2025-06-18";
const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
/// Sessions kept at once; the least recently used gives way, and its client opens another on
/// the 404. T3 Code's server keeps one per linked environment, a new one after each restart.
const MAX_SESSIONS: usize = 16;

/// The most a friend's answer to a tool call may hold. Their host reads at most 16 MiB from its
/// T3 and answers with that text inside one JSON-RPC response, where JSON's escaping at most
/// doubles it.
const MAX_TOOL_ANSWER: usize = 32 << 20;
/// How long the friend may take to answer a tool call, head and body: their host answers only
/// once T3 is done with it, `t3_thread_wait` alone holds up to 45 s, and a launch may set up a
/// worktree. T3 Code's server waits without limit ("a forwarded tool call may wait for
/// minutes"); this ends a call a friend's host holds open, or trickles, without end.
const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;

/// This proxy's MCP sessions, by id, with when each was last used.
#[derive(Debug, Default)]
pub(super) struct Sessions(Mutex<HashMap<String, Instant>>);

impl Sessions {
    fn open(&self) -> String {
        let id = random_token();
        let mut sessions = self.0.lock().unwrap();
        if sessions.len() >= MAX_SESSIONS {
            let idlest = sessions
                .iter()
                .min_by_key(|(_, used)| **used)
                .map(|(id, _)| id.clone());
            sessions.remove(&idlest.expect("a full map has an idlest session"));
        }
        sessions.insert(id.clone(), Instant::now());
        id
    }

    /// Whether `id` is a live session, marking it used.
    fn resume(&self, id: &str) -> bool {
        match self.0.lock().unwrap().get_mut(id) {
            Some(used) => {
                *used = Instant::now();
                true
            }
            None => false,
        }
    }
}

/// One message to `/mcp`, admitted by the link token.
pub(super) async fn serve(proxy: &Proxy, parts: Parts, body: Body) -> Response {
    if parts.method != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response();
    }
    // As T3 answers: its server sends JSON, a web page could send what needs no preflight.
    if !json_body(&parts.headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(body) = axum::body::to_bytes(body, MAX_MCP_REQUEST).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let message = match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Object(message)) => message,
        Ok(Value::Array(_)) => {
            return rpc_error(
                StatusCode::BAD_REQUEST,
                Value::Null,
                INVALID_REQUEST,
                "Batches are not supported.",
            );
        }
        Ok(_) => {
            return rpc_error(
                StatusCode::BAD_REQUEST,
                Value::Null,
                INVALID_REQUEST,
                "Expected a JSON-RPC message.",
            );
        }
        Err(_) => return rpc_error(StatusCode::OK, Value::Null, PARSE_ERROR, "Parse error."),
    };
    let method = message.get("method").and_then(Value::as_str);
    let id = message.get("id").cloned();
    if let (Some("initialize"), Some(id)) = (method, &id) {
        return initialize(proxy, id.clone());
    }
    let session = parts
        .headers
        .get(SESSION_HEADER)
        .and_then(|session| session.to_str().ok());
    if !session.is_some_and(|session| proxy.sessions.resume(session)) {
        return rpc_error(
            StatusCode::NOT_FOUND,
            Value::Null,
            INVALID_REQUEST,
            "Unknown session; initialize again.",
        );
    }
    match (method, id) {
        (Some("tools/call"), Some(_)) => call(proxy, parts, body).await,
        (Some(method), Some(id)) => {
            let message = format!("{method} is not offered here.");
            rpc_error(StatusCode::OK, id, METHOD_NOT_FOUND, &message)
        }
        // Notifications, and responses to requests this proxy never makes.
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

fn initialize(proxy: &Proxy, id: Value) -> Response {
    let result = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "Co-op for T3 Code", "version": env!("CARGO_PKG_VERSION") },
    });
    let headers = [
        (SESSION_HEADER, proxy.sessions.open()),
        (PROTOCOL_HEADER, PROTOCOL_VERSION.to_owned()),
    ];
    let body = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    (headers, Json(body)).into_response()
}

/// Carries the tool call to the friend: its JSON-RPC request as received, to `/mcp` without
/// query, with the allowlisted headers (`t3-mode-limit` among them) and the `link` marker. Their
/// answer is read whole ([`MAX_TOOL_ANSWER`], [`TOOL_CALL_TIMEOUT`]) and goes on as one body:
/// T3 Code's server buffers it whole and waits without limit.
async fn call(proxy: &Proxy, mut parts: Parts, body: Bytes) -> Response {
    parts.uri = Uri::from_static(MCP);
    let answer = forward::json_answer(
        proxy,
        Access::Link,
        &parts,
        Body::from(body),
        MAX_TOOL_ANSWER,
        TOOL_CALL_TIMEOUT,
    )
    .await;
    match answer {
        Ok(answer) => ([(header::CONTENT_TYPE, "application/json")], answer).into_response(),
        // Only this proxy says 401 (revoked), 403 or 404 (session gone): `json_answer` gives
        // none of them for the friend.
        Err(unanswered) => unanswered.into_response(),
    }
}

fn rpc_error(status: StatusCode, id: Value, code: i64, message: &str) -> Response {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    });
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_idlest_session_gives_way() {
        let sessions = Sessions::default();
        let first = sessions.open();
        let rest: Vec<String> = (1..MAX_SESSIONS).map(|_| sessions.open()).collect();
        assert!(sessions.resume(&first), "used again: no longer the idlest");
        sessions.open();
        assert!(sessions.resume(&first));
        assert!(!sessions.resume(&rest[0]));
        assert!(rest[1..].iter().all(|id| sessions.resume(id)));
        assert!(!sessions.resume("forged"));
    }
}
