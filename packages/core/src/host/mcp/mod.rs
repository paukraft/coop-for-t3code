//! One agent tool call: a `POST /mcp` the guest proxy marked as its agent link's
//! ([`crate::wire::t3::Access::Link`]), whose body is one JSON-RPC `tools/call`. Judged by
//! [`coop_policy::mcp`] with the friend's grant, run in this app's own MCP session on its T3 Code
//! ([`client`]), and answered `200` with the filtered result. Each of T3's results is judged
//! under the grant current when it arrives; a list the policy pages itself is called again for
//! T3's next page until it is done. A refusal is a tool result with `isError`. Anything that is
//! not a tool call is answered as a JSON-RPC error, reaching neither the policy nor T3.
//!
//! Statuses other than 200 are the host's own trouble: 503 when T3 Code (or this app's
//! credential on it) is not to be had, 502 when it answered what this proxy cannot use, 500
//! when a chat the call started could not be recorded as the friend's (the answer is then not
//! delivered). Never 401, 403 or 404, which the friend's T3 Code reads as its link's own fate.
//!
//! A friend runs at most a few calls at once and has a few more wait ([`Friend::tool_call`],
//! [`Friend::admit_tool_call`]); a call's body is read only once it runs. Its parsing, T3's
//! answer and the reply are buffered only in turns shared with rewritten HTTP answers
//! ([`Friend::rewrite`]), which bounds what a friend can make the host hold (see `friends`). A
//! call ends within [`DEADLINE`], paging included. As for forwarded requests, a call still
//! running when the friend's grant narrows is cut.

mod client;
mod credential;

use std::time::Duration;

use coop_policy::mcp::{self, Answered, Judged, ToolResult};
use coop_policy::{Grant, Policy};
use iroh::endpoint::{ReadToEndError, RecvStream, SendStream, VarInt};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, watch};

use self::client::CallError;
pub(super) use self::client::Client;
use super::friends::Friend;
use super::http::{busy_body, respond, respond_json, unavailable_body};
use super::{HostProxy, narrowed};
use crate::store::State;
use crate::wire::t3::{Headers, MAX_MCP_REQUEST};

const MODE_LIMIT_HEADER: &str = "t3-mode-limit";
/// How long one call may take, from its arrival to its answer, waiting for its turn, signing in
/// and every page of a list included: inside the 10 minutes the guest proxy waits in all.
const DEADLINE: Duration = Duration::from_secs(9 * 60);

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// `friend`'s tool call, its body following on `recv`. It was routed under `grant`, read from
/// `store`, which `narrowed` then watches.
pub(super) async fn serve(
    proxy: &HostProxy,
    friend: &Friend,
    store: watch::Receiver<State>,
    grant: Grant,
    headers: &Headers,
    mut send: SendStream,
    recv: RecvStream,
) {
    let Some(_admitted) = friend.admit_tool_call() else {
        return respond(&mut send, 429, Some(&busy_body())).await;
    };
    let call = tokio::time::timeout(
        DEADLINE,
        serve_call(proxy, friend, mode_limit(headers), &mut send, recv),
    );
    tokio::select! {
        done = call => if done.is_err() {
            tracing::debug!("tool call of {} ran out of time", friend.id().fmt_short());
            respond(&mut send, 504, None).await;
        },
        () = narrowed(store, friend.id(), grant) => {
            let _ = send.reset(VarInt::from_u32(0));
        }
    }
}

/// Runs the call once it has its turn, and answers it.
async fn serve_call(
    proxy: &HostProxy,
    friend: &Friend,
    mode_limit: Option<String>,
    send: &mut SendStream,
    mut recv: RecvStream,
) {
    let _slot = friend.tool_call().await;
    let body = match recv.read_to_end(MAX_MCP_REQUEST).await {
        Ok(body) => body,
        Err(ReadToEndError::TooLong) => return respond(send, 413, None).await,
        Err(ReadToEndError::Read(_)) => return respond(send, 400, None).await,
    };
    let turn = friend.rewrite().await;
    let ToolCall {
        id,
        name,
        arguments,
    } = match ToolCall::parse(body) {
        Ok(call) => call,
        Err(error) => return respond(send, 200, Some(&error)).await,
    };
    match run(proxy, friend, &name, arguments, mode_limit, turn).await {
        // Written in its turn: the reply is as large as the answer.
        Ok((result, _turn)) => respond_json(send, 200, reply(&id, &result)).await,
        Err(failed) => {
            tracing::debug!("tool call of {}: {failed}", friend.id().fmt_short());
            failed.respond(send).await
        }
    }
}

/// Judges the call, runs it on T3 page by page as the policy asks, and records what it made.
/// `turn` is the rewrite turn the call was parsed in; it is let go while T3 works, and the one
/// the result comes with is held until the reply is written.
async fn run(
    proxy: &HostProxy,
    friend: &Friend,
    name: &str,
    arguments: Value,
    mode_limit: Option<String>,
    turn: OwnedSemaphorePermit,
) -> Result<(ToolResult, OwnedSemaphorePermit), Failed> {
    let identity = proxy.identity(friend.id());
    let judged = {
        let (identity, name) = (identity.clone(), name.to_owned());
        judge(proxy, friend, move |policy| {
            mcp::judge(policy, &identity, &name, arguments, mode_limit.as_deref())
        })
        .await?
    };
    let (mut arguments, mode_limit, mut pending) = match judged {
        Judged::Answer(result) => return Ok((applied(proxy, friend, result).await?, turn)),
        Judged::Forward {
            arguments,
            mode_limit,
            pending,
        } => (arguments, mode_limit, pending),
    };
    drop(turn);
    loop {
        let called = proxy.tools.call(name, arguments, &mode_limit).await?;
        let turn = friend.rewrite().await;
        let answer = client::answer(called).await?;
        let identity = identity.clone();
        let answered = judge(proxy, friend, move |policy| {
            mcp::answer(&pending, policy, &identity, &answer.text, answer.is_error)
        })
        .await?;
        match answered {
            Answered::Next {
                arguments: next,
                pending: more,
            } => (arguments, pending) = (next, more),
            Answered::Done(result) => return Ok((applied(proxy, friend, result).await?, turn)),
        }
    }
}

/// `result`, once its events are carried out.
async fn applied(
    proxy: &HostProxy,
    friend: &Friend,
    result: ToolResult,
) -> Result<ToolResult, Failed> {
    let applied = proxy.apply(friend, &result.events).await;
    applied.then_some(result).ok_or(Failed::NotSaved)
}

/// `f` under the friend's grant of this moment.
async fn judge<R: Send + 'static>(
    proxy: &HostProxy,
    friend: &Friend,
    f: impl FnOnce(&Policy) -> R + Send + 'static,
) -> Result<R, Failed> {
    let grant = proxy.grant(friend.id()).ok_or(Failed::Unshared)?;
    proxy.judge(grant, f).await.ok_or(Failed::Unshared)
}

/// The answer: the result's text and nothing else, which is all the friend's T3 Code reads.
fn reply(id: &Value, result: &ToolResult) -> Vec<u8> {
    #[derive(Serialize)]
    struct Reply<'a> {
        jsonrpc: &'static str,
        id: &'a Value,
        result: Outcome<'a>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Outcome<'a> {
        content: [Content<'a>; 1],
        is_error: bool,
    }
    #[derive(Serialize)]
    struct Content<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        text: &'a str,
    }
    let reply = Reply {
        jsonrpc: "2.0",
        id,
        result: Outcome {
            content: [Content {
                kind: "text",
                text: &result.text,
            }],
            is_error: result.is_error,
        },
    };
    serde_json::to_vec(&reply).expect("JSON values serialize")
}

/// The `t3-mode-limit` the call came with. Repeated, the values are joined as HTTP joins
/// them, which the policy then refuses as malformed.
fn mode_limit(headers: &Headers) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(MODE_LIMIT_HEADER))
        .map(|(_, value)| value.as_str())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// A JSON-RPC `tools/call` request.
#[derive(Debug, PartialEq)]
struct ToolCall {
    /// Echoed in the answer.
    id: Value,
    name: String,
    /// An object; `{}` when the call had none.
    arguments: Value,
}

impl ToolCall {
    /// The call `body` carries, or the JSON-RPC error that answers it. Nothing of the body is
    /// kept but the call: its arguments are moved out of the parsed message.
    fn parse(body: Vec<u8>) -> Result<ToolCall, Value> {
        let parsed = serde_json::from_slice::<Value>(&body);
        drop(body);
        let Ok(mut message) = parsed else {
            return Err(rpc_error(&Value::Null, PARSE_ERROR, "Parse error."));
        };
        let id = match message.get("id") {
            Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
            _ => {
                let message = "Expected one JSON-RPC request.";
                return Err(rpc_error(&Value::Null, INVALID_REQUEST, message));
            }
        };
        if message["jsonrpc"] != "2.0" {
            return Err(rpc_error(&id, INVALID_REQUEST, "Expected JSON-RPC 2.0."));
        }
        if message["method"] != "tools/call" {
            let message = "Only tools/call is offered here.";
            return Err(rpc_error(&id, METHOD_NOT_FOUND, message));
        }
        let params = &mut message["params"];
        let arguments = match params.get_mut("arguments").map(Value::take) {
            None | Some(Value::Null) => json!({}),
            Some(arguments @ Value::Object(_)) => arguments,
            Some(_) => {
                return Err(rpc_error(
                    &id,
                    INVALID_PARAMS,
                    "arguments is not an object.",
                ));
            }
        };
        let Some(name) = params["name"].as_str() else {
            return Err(rpc_error(&id, INVALID_PARAMS, "name is required."));
        };
        Ok(ToolCall {
            name: name.to_owned(),
            arguments,
            id,
        })
    }
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Why a call got no tool result.
#[derive(Debug, thiserror::Error)]
enum Failed {
    /// The friend's grant or the host's mirror is gone, or judging failed.
    #[error("sharing unavailable")]
    Unshared,
    #[error(transparent)]
    Upstream(#[from] CallError),
    /// A chat the call started could not be recorded as the friend's.
    #[error("the host could not save")]
    NotSaved,
}

impl Failed {
    async fn respond(self, send: &mut SendStream) {
        match self {
            Failed::Unshared | Failed::Upstream(CallError::Unavailable(_)) => {
                respond(send, 503, Some(&unavailable_body())).await
            }
            Failed::Upstream(_) => respond(send, 502, None).await,
            Failed::NotSaved => respond(send, 500, None).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tool_calls_are_read() {
        let call = ToolCall::parse(
            br#"{"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"t3_thread_read","arguments":{"threadId":"t"}}}"#.to_vec(),
        );
        assert_eq!(
            call,
            Ok(ToolCall {
                id: json!("a"),
                name: "t3_thread_read".into(),
                arguments: json!({"threadId": "t"}),
            })
        );
        let bare = ToolCall::parse(
            br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"x"}}"#.to_vec(),
        );
        assert_eq!(bare.unwrap().arguments, json!({}));
        for (body, code) in [
            (&b"{"[..], PARSE_ERROR),
            (br#"[{"jsonrpc":"2.0","id":1,"method":"tools/call"}]"#, INVALID_REQUEST),
            (br#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"x"}}"#, INVALID_REQUEST),
            (br#"{"jsonrpc":"2.0","id":null,"method":"tools/call"}"#, INVALID_REQUEST),
            (br#"{"id":1,"method":"tools/call","params":{"name":"x"}}"#, INVALID_REQUEST),
            (br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#, METHOD_NOT_FOUND),
            (br#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#, METHOD_NOT_FOUND),
            (br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#, INVALID_PARAMS),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":[]}}"#,
                INVALID_PARAMS,
            ),
        ] {
            let error = ToolCall::parse(body.to_vec()).unwrap_err();
            assert_eq!(error["error"]["code"], code, "{}", String::from_utf8_lossy(body));
        }
    }

    #[test]
    fn mode_limits_pass_once() {
        let headers = |values: &[&str]| -> Headers {
            values
                .iter()
                .map(|value| ("T3-Mode-Limit".to_owned(), (*value).to_owned()))
                .collect()
        };
        assert_eq!(mode_limit(&headers(&[])), None);
        assert_eq!(
            mode_limit(&headers(&["auto/plan"])).as_deref(),
            Some("auto/plan")
        );
        assert_eq!(
            mode_limit(&headers(&["auto/plan", "full-access/default"])).as_deref(),
            Some("auto/plan, full-access/default")
        );
    }
}
