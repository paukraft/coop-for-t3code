//! The host app's MCP session on its own T3 Code's `/mcp` (protocol 2025-06-18, stateful), in
//! which every friend's tool calls run under [`Credential`]. One session for the whole app:
//! opened on the first call (`initialize`, keeping `Mcp-Session-Id`, then
//! `notifications/initialized`), shared by concurrent calls, opened anew once when T3 no longer
//! knows it (404, as after a restart). A call T3 turns down with 401 is made once more with a
//! renewed credential. Opening a session is bounded ([`HANDSHAKE_TIMEOUT`]); how long a call may
//! run is its caller's deadline.
//!
//! Requests carry what T3 requires and nothing of the friend's but the mode limit the policy
//! gave: no `Origin` (T3 refuses any), no cookies, and the client reaches T3 and nothing else
//! (see [`T3Local::http`]). Of the answer only the JSON-RPC message is read, as JSON or as the one
//! SSE event that carries it: T3's headers (`T3-Link-Expires-At` is for peer links, which this
//! client is not) never reach a friend.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::credential::Credential;
use crate::host::http::read_bounded;
use crate::t3local::T3Local;

const PROTOCOL_VERSION: &str = "2025-06-18";
const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
const MODE_LIMIT_HEADER: &str = "t3-mode-limit";
/// T3 answers a request as JSON or as an event stream, and takes none that does not accept both.
const ACCEPTS: &str = "application/json, text/event-stream";
/// `initialize` and `notifications/initialized` on loopback; T3 answers them at once.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest answer buffered: a thread read is at most 100 items of at most 20,000 characters
/// (2M characters, several MB as escaped UTF-8), and T3 sends it twice (the text and
/// `structuredContent`).
const MAX_ANSWER: usize = 16 << 20;

pub(in crate::host) struct Client {
    t3: T3Local,
    credential: Credential,
    /// The session's id once opened. Held while one is opened, so concurrent callers share it.
    session: Mutex<Option<String>>,
    /// JSON-RPC ids: unique per request, since concurrent calls share the session.
    ids: AtomicU64,
}

/// T3's `200` to a `tools/call`, unread, and the JSON-RPC id it must answer.
pub(super) struct Called {
    response: reqwest::Response,
    id: u64,
}

/// T3's result: its `content[].text` joined, and `isError`.
pub(super) struct ToolAnswer {
    pub(super) text: String,
    pub(super) is_error: bool,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum CallError {
    /// T3 Code is not running, not answering, or no credential could be had.
    #[error("T3 Code is unavailable: {0:#}")]
    Unavailable(anyhow::Error),
    /// T3 Code turned the request down, also after a new session or credential.
    #[error("T3 Code answered a tool call with {0}")]
    Refused(StatusCode),
    #[error("T3 Code's answer to a tool call {0}")]
    Malformed(&'static str),
}

type Result<T> = std::result::Result<T, CallError>;

/// Why one try at a call did not get T3's answer.
enum Miss {
    /// T3 refused the credential.
    Unauthorized,
    /// T3 does not know this session.
    UnknownSession(String),
    Failed(CallError),
}

impl From<CallError> for Miss {
    fn from(error: CallError) -> Self {
        Miss::Failed(error)
    }
}

impl Client {
    pub(in crate::host) fn new(t3: T3Local) -> Self {
        Self {
            credential: Credential::new(t3.clone()),
            t3,
            session: Mutex::default(),
            ids: AtomicU64::new(1),
        }
    }

    /// `tools/call` of `name` with `arguments` (exactly these params, nothing else) under
    /// `mode_limit`. The arguments are only kept serialized.
    pub(super) async fn call(
        &self,
        name: &str,
        arguments: Value,
        mode_limit: &str,
    ) -> Result<Called> {
        #[derive(Serialize)]
        struct Request<'a> {
            jsonrpc: &'static str,
            id: u64,
            method: &'static str,
            params: Params<'a>,
        }
        #[derive(Serialize)]
        struct Params<'a> {
            name: &'a str,
            arguments: Value,
        }
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let request = Request {
            jsonrpc: "2.0",
            id,
            method: "tools/call",
            params: Params { name, arguments },
        };
        let body = Bytes::from(serde_json::to_vec(&request).expect("JSON values serialize"));
        drop(request);
        let mut token = self
            .credential
            .token()
            .await
            .map_err(CallError::Unavailable)?;
        let (mut renewed, mut reopened) = (false, false);
        loop {
            match self.attempt(&token, &body, mode_limit).await {
                Ok(response) => return Ok(Called { response, id }),
                Err(Miss::Unauthorized) if !renewed => {
                    renewed = true;
                    token = self
                        .credential
                        .renew(&token)
                        .await
                        .map_err(CallError::Unavailable)?;
                }
                Err(Miss::UnknownSession(session)) if !reopened => {
                    reopened = true;
                    self.forget(&session).await;
                }
                Err(Miss::Unauthorized) => {
                    return Err(CallError::Refused(StatusCode::UNAUTHORIZED));
                }
                Err(Miss::UnknownSession(_)) => {
                    return Err(CallError::Refused(StatusCode::NOT_FOUND));
                }
                Err(Miss::Failed(error)) => return Err(error),
            }
        }
    }

    async fn attempt(
        &self,
        token: &str,
        body: &Bytes,
        mode_limit: &str,
    ) -> std::result::Result<reqwest::Response, Miss> {
        let session = self.session(token).await?;
        let request = self.post(token, Some(&session), Some(mode_limit), body.clone())?;
        let response = send(request).await?;
        match response.status() {
            StatusCode::OK => Ok(response),
            StatusCode::UNAUTHORIZED => Err(Miss::Unauthorized),
            StatusCode::NOT_FOUND => Err(Miss::UnknownSession(session)),
            status => Err(CallError::Refused(status).into()),
        }
    }

    /// The session's id, opened under `token` unless there is one.
    async fn session(&self, token: &str) -> std::result::Result<String, Miss> {
        let mut session = self.session.lock().await;
        if let Some(id) = session.as_ref() {
            return Ok(id.clone());
        }
        let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
            "clientInfo": {"name": "coop-for-t3code", "version": env!("CARGO_PKG_VERSION")}}});
        let request = self.post(token, None, None, Bytes::from(initialize.to_string()))?;
        let response = send(request.timeout(HANDSHAKE_TIMEOUT)).await?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(Miss::Unauthorized),
            status => return Err(CallError::Refused(status).into()),
        }
        let id = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|id| id.to_str().ok())
            .ok_or(CallError::Malformed("opened no session"))?
            .to_owned();
        // As T3's own client: what T3 answers a notification does not matter.
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let request = self.post(token, Some(&id), None, Bytes::from(initialized.to_string()))?;
        send(request.timeout(HANDSHAKE_TIMEOUT)).await?;
        *session = Some(id.clone());
        Ok(id)
    }

    /// Drops the session `stale`, unless another caller already opened a new one.
    async fn forget(&self, stale: &str) {
        let mut session = self.session.lock().await;
        if session.as_deref() == Some(stale) {
            *session = None;
        }
    }

    fn post(
        &self,
        token: &str,
        session: Option<&str>,
        mode_limit: Option<&str>,
        body: Bytes,
    ) -> Result<reqwest::RequestBuilder> {
        let origin = self.t3.origin().map_err(CallError::Unavailable)?;
        let bearer = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            CallError::Unavailable(anyhow::anyhow!("the MCP token is not a header value"))
        })?;
        let mut request = self
            .t3
            .http()
            .post(format!("{}/mcp", origin.trim_end_matches('/')))
            .header(AUTHORIZATION, bearer)
            .header(ACCEPT, ACCEPTS)
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        if let Some(session) = session {
            request = request
                .header(SESSION_HEADER, session)
                .header(PROTOCOL_HEADER, PROTOCOL_VERSION);
        }
        if let Some(mode_limit) = mode_limit {
            request = request.header(MODE_LIMIT_HEADER, mode_limit);
        }
        Ok(request)
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    request
        .send()
        .await
        .map_err(|error| CallError::Unavailable(error.into()))
}

/// Reads the result of a [`Client::call`] (at most [`MAX_ANSWER`]), which must answer its
/// request. A JSON-RPC error is a failure as T3's own linker reads it: `invalid_request` with
/// its message.
pub(super) async fn answer(called: Called) -> Result<ToolAnswer> {
    let Called { response, id } = called;
    let streamed = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    let body = read_bounded(response, MAX_ANSWER)
        .await
        .ok_or(CallError::Malformed("is too large or broke off"))?;
    let message = if streamed {
        streamed_response(&body)
    } else {
        serde_json::from_slice(&body).ok()
    };
    drop(body);
    let message = message.ok_or(CallError::Malformed("is not a JSON-RPC response"))?;
    if message["id"] != id {
        return Err(CallError::Malformed("answers another request"));
    }
    tool_answer(&message)
}

/// The JSON-RPC response among an event stream's events (progress or log notifications may come
/// first). Each event's `data:` lines joined are one message; lines end in CRLF, LF or CR.
fn streamed_response(body: &[u8]) -> Option<Value> {
    let body = std::str::from_utf8(body)
        .ok()?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    body.split("\n\n").find_map(|event| {
        let data: Vec<&str> = event
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| data.strip_prefix(' ').unwrap_or(data))
            .collect();
        let message: Value = serde_json::from_str(&data.join("\n")).ok()?;
        (message.get("result").is_some() || message.get("error").is_some()).then_some(message)
    })
}

fn tool_answer(message: &Value) -> Result<ToolAnswer> {
    if let Some(error) = message.get("error") {
        let said = error["message"].as_str().unwrap_or_default();
        return Ok(ToolAnswer {
            text: json!({"code": "invalid_request", "message": said}).to_string(),
            is_error: true,
        });
    }
    let result = &message["result"];
    let content = result["content"]
        .as_array()
        .ok_or(CallError::Malformed("carries no content"))?;
    Ok(ToolAnswer {
        text: content
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        is_error: result["isError"] == true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_response_is_found_among_streamed_events() {
        let body = concat!(
            "event: message\rdata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\r",
            "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\r\n\r\n",
            ": keepalive\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":3,\n",
            "data: \"result\":{\"content\":[{\"type\":\"text\",\"text\":\"a\"},",
            "{\"type\":\"text\",\"text\":\"b\"}]}}\n\n",
        );
        let message = streamed_response(body.as_bytes()).unwrap();
        let answer = tool_answer(&message).unwrap();
        assert_eq!((answer.text.as_str(), answer.is_error), ("ab", false));
        assert!(streamed_response(b"data: {\"method\":\"x\"}\n\n").is_none());
    }

    #[test]
    fn errors_read_as_the_linker_reads_them() {
        let failed = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [
            {"type": "text", "text": "{\"code\":\"thread_not_found\"}"}], "isError": true}});
        let answer = tool_answer(&failed).unwrap();
        assert!(answer.is_error && answer.text.contains("thread_not_found"));
        let error = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "bad"}});
        let answer = tool_answer(&error).unwrap();
        assert!(answer.is_error);
        assert_eq!(
            serde_json::from_str::<Value>(&answer.text).unwrap(),
            json!({"code": "invalid_request", "message": "bad"})
        );
        assert!(tool_answer(&json!({"jsonrpc": "2.0", "id": 1, "result": {}})).is_err());
    }
}
