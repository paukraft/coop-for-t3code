//! The empty environment T3 Code gets of everyone who is not shown there
//! ([`crate::store::State::shown_in_t3`]): a friend the user hides ("Show in T3 Code" off), and
//! someone who is no friend any more.
//!
//! Answering T3 Code here instead of forwarding to the friend means hiding takes effect at once
//! even while the friend is offline (where forwarding would return 503 and leave T3 Code showing
//! its cached projects and chats) or running an older Co-op build that ignores `hidden`. As soon
//! as the user shows the friend again, open sockets close with 1012 so T3 Code reconnects to the
//! real host.

use axum::Json;
use axum::extract::ws::{self, Message, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use coop_policy::close_code;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};

use super::socket::close_client;
use super::{Proxy, unavailable};

/// The `ServerAuthDescriptor` advertised while hidden locally.
fn auth_descriptor() -> Value {
    json!({
        "policy": "loopback-browser",
        "bootstrapMethods": ["one-time-token"],
        "sessionMethods": ["bearer-access-token", "dpop-access-token"],
        "sessionCookieName": "t3_session",
    })
}

/// The `ExecutionEnvironmentDescriptor` advertised while hidden locally: names this pair's
/// environment id and omits `databaseMigration` (so T3 Code does not try to resume a cached
/// snapshot from before hiding) and agent-link capabilities (`mcpModeLimitHeader`, `linkFence`).
pub(super) fn descriptor(proxy: &Proxy) -> Value {
    json!({
        "environmentId": proxy.environment_id,
        "label": proxy.hidden_label(),
        "platform": { "os": "unknown", "arch": "other" },
        "serverVersion": "0.1.13",
        "orchestrationProtocolVersion": 2,
        "capabilities": {
            "repositoryIdentity": false,
            "connectionProbe": true,
            "accessTokenRenewal": true,
        },
    })
}

fn auth_session() -> Value {
    json!({
        "authenticated": true,
        "auth": auth_descriptor(),
        "scopes": ["orchestration:read"],
        "permissions": ["orchestration:read", "filesystem:read"],
    })
}

fn empty_shell() -> Value {
    json!({
        "schemaVersion": 1,
        "snapshotSequence": 0,
        "projects": [],
        "threads": [],
        "archivedThreads": [],
    })
}

fn server_config(descriptor: &Value) -> Value {
    json!({
        "environment": descriptor,
        "auth": auth_descriptor(),
        "cwd": "/",
        "keybindingsConfigPath": "/",
        "keybindings": [],
        "issues": [],
        "providers": [],
        "availableEditors": [],
        "observability": {
            "logsDirectoryPath": "/",
            "localTracingEnabled": false,
            "otlpTracesEnabled": false,
            "otlpMetricsEnabled": false,
            "otlpLogsEnabled": false,
        },
        "settings": {},
    })
}

/// Plain HTTP routes while the friend is hidden locally.
pub(super) fn http(proxy: &Proxy, parts: &Parts) -> Response {
    let method = &parts.method;
    let path = parts.uri.path();
    match (method, path) {
        (&Method::GET, "/.well-known/t3/environment") => Json(descriptor(proxy)).into_response(),
        (&Method::GET, "/api/auth/session") => Json(auth_session()).into_response(),
        (&Method::GET, "/api/orchestration/shell") => Json(empty_shell()).into_response(),
        (&Method::POST, "/api/observability/v1/traces") => StatusCode::NO_CONTENT.into_response(),
        (&Method::GET, p) if p.starts_with("/api/orchestration/threads/") => {
            (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"}))).into_response()
        }
        (&Method::GET | &Method::HEAD, p) if p.starts_with("/api/assets/") => {
            (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"}))).into_response()
        }
        (&Method::POST, p) if p.starts_with("/api/attachments/upload/") => {
            (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"}))).into_response()
        }
        _ => (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "forbidden", "message": "This friend is hidden from T3 Code."})),
        )
            .into_response(),
    }
}

/// Agent MCP calls while the friend is hidden locally: refused without revoking the link.
pub(super) fn mcp() -> Response {
    unavailable()
}

/// Local `/ws` while the friend is hidden: answers T3 Code's Effect RPC handshake and shell
/// subscription with an empty environment, then closes with 1012 once the friend is shown again.
pub(super) async fn websocket(proxy: &Proxy, upgrade: WebSocketUpgrade, parts: &Parts) -> Response {
    if parts.uri.path() != "/ws" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "forbidden", "message": "This friend is hidden from T3 Code."})),
        )
            .into_response();
    }
    let protocol_ok = parts
        .uri
        .query()
        .unwrap_or_default()
        .split('&')
        .any(|pair| pair == "orchestrationProtocol=2");
    if !protocol_ok {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code": "orchestration_protocol_incompatible",
                "orchestrationProtocolVersion": 2,
            })),
        )
            .into_response();
    }
    let peer_id = proxy.peer.id();
    let mut store = proxy.store.subscribe();
    if store.borrow_and_update().shown_in_t3(&peer_id) {
        return unavailable();
    }
    let desc = descriptor(proxy);
    let stopped = proxy.stopping.stopped();
    upgrade.on_upgrade(move |socket| async move {
        let shown = async move {
            let _ = store.wait_for(|state| state.shown_in_t3(&peer_id)).await;
        };
        run_rpc(socket, desc, shown, stopped).await;
    })
}

async fn run_rpc(
    socket: WebSocket,
    desc: Value,
    shown: impl Future<Output = ()>,
    stopped: impl Future<Output = ()>,
) {
    let (mut to_client, mut from_client) = socket.split();
    tokio::pin!(shown);
    tokio::pin!(stopped);
    let close = loop {
        tokio::select! {
            message = from_client.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    for reply in handle_frame(&desc, &text) {
                        if to_client.send(Message::text(reply.to_string())).await.is_err() {
                            return;
                        }
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                    let _ = to_client.close().await;
                    return;
                }
                Some(Ok(Message::Binary(_))) => {}
            },
            () = &mut shown => {
                break ws::CloseFrame {
                    code: close_code::SERVICE_RESTART,
                    reason: "access changed".into(),
                };
            }
            () = &mut stopped => {
                break ws::CloseFrame {
                    code: close_code::GOING_AWAY,
                    reason: "environment closed".into(),
                };
            }
        }
    };
    close_client(&mut to_client, &mut from_client, Some(close)).await;
}

fn handle_frame(desc: &Value, text: &str) -> Vec<Value> {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let messages = match parsed {
        Value::Array(items) => items,
        one => vec![one],
    };
    let mut replies = Vec::new();
    for message in messages {
        match message["_tag"].as_str() {
            Some("Ping") => replies.push(json!({"_tag": "Pong"})),
            Some("Interrupt") => {
                if let Some(id) = message.get("requestId") {
                    replies.push(json!({
                        "_tag": "Exit",
                        "requestId": id,
                        "exit": { "_tag": "Failure", "cause": [{ "_tag": "Interrupt", "fiberId": 1 }] },
                    }));
                }
            }
            Some("Request") => {
                let Some(id) = message.get("id") else {
                    continue;
                };
                let Some(tag) = message["tag"].as_str() else {
                    continue;
                };
                let payload = &message["payload"];
                handle_request(desc, id, tag, payload, &mut replies);
            }
            _ => {}
        }
    }
    replies
}

fn exit_ok(id: &Value, value: Value) -> Value {
    json!({
        "_tag": "Exit",
        "requestId": id,
        "exit": { "_tag": "Success", "value": value },
    })
}

fn chunk(id: &Value, values: Vec<Value>) -> Value {
    json!({
        "_tag": "Chunk",
        "requestId": id,
        "values": values,
    })
}

fn exit_denied(id: &Value) -> Value {
    json!({
        "_tag": "Exit",
        "requestId": id,
        "exit": {
            "_tag": "Failure",
            "cause": [{
                "_tag": "Fail",
                "error": {
                    "_tag": "EnvironmentAuthorizationError",
                    "message": "This friend is hidden from T3 Code.",
                    "requiredScope": "orchestration:read",
                    "requiredPermission": "orchestration:read",
                },
            }],
        },
    })
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn handle_request(desc: &Value, id: &Value, tag: &str, payload: &Value, replies: &mut Vec<Value>) {
    match tag {
        "server.probe" => replies.push(exit_ok(id, json!({}))),
        "server.getConfig" => replies.push(exit_ok(id, server_config(desc))),
        "server.refreshProviders" => replies.push(exit_ok(id, json!({"providers": []}))),
        "server.reportClientActivity"
        | "pullRequests.invalidate"
        | "pullRequests.reportState"
        | "preview.reportProfiles"
        | "preview.reportStatus" => replies.push(exit_ok(id, Value::Null)),
        "subscribeServerConfig" => {
            let mut items = vec![json!({
                "version": 1,
                "type": "snapshot",
                "config": server_config(desc),
            })];
            if payload["environmentThemes"] == Value::Bool(true) {
                items.push(json!({
                    "version": 1,
                    "type": "environmentThemesUpdated",
                    "payload": { "themes": [] },
                }));
            }
            if payload["usageLimitSources"] == Value::Bool(true) {
                items.push(json!({
                    "version": 1,
                    "type": "usageLimitSourcesUpdated",
                    "payload": { "sources": [] },
                }));
            }
            replies.push(chunk(id, items));
        }
        "subscribeServerLifecycle" => {
            replies.push(chunk(
                id,
                vec![
                    json!({
                        "version": 1,
                        "sequence": 0,
                        "type": "welcome",
                        "payload": {
                            "environment": desc,
                            "cwd": "/",
                            "projectName": "Nothing shared",
                        },
                    }),
                    json!({
                        "version": 1,
                        "sequence": 1,
                        "type": "ready",
                        "payload": {
                            "at": now_iso(),
                            "environment": desc,
                        },
                    }),
                ],
            ));
        }
        "orchestration.subscribeShell" => {
            replies.push(chunk(
                id,
                vec![json!({
                    "kind": "snapshot",
                    "snapshot": empty_shell(),
                })],
            ));
            replies.push(chunk(
                id,
                vec![json!({
                    "kind": "snapshot",
                    "snapshot": empty_shell(),
                    "resolvedRepositoryIdentityRoots": [],
                })],
            ));
            if payload["requestCompletionMarker"] == Value::Bool(true) {
                replies.push(chunk(id, vec![json!({ "kind": "synchronized" })]));
            }
        }
        "orchestration.getArchivedShellSnapshot" => replies.push(exit_ok(
            id,
            json!({
                "schemaVersion": 1,
                "snapshotSequence": 0,
                "projects": [],
                "threads": [],
            }),
        )),
        "orchestration.searchThreads" => replies.push(exit_ok(id, json!({"matches": []}))),
        "orchestration.getThreadTitles" | "orchestration.getThreadLinkMetadata" => {
            replies.push(exit_ok(id, json!({})))
        }
        "subscribeDiscoveredLocalServers" => {
            replies.push(chunk(
                id,
                vec![json!({ "servers": [], "scannedAt": now_iso() })],
            ));
        }
        "subscribePreviewEvents" => {}
        "scheduledTasks.subscribe" => {
            replies.push(chunk(id, vec![json!({ "tasks": [] })]));
        }
        _ => replies.push(exit_denied(id)),
    }
}
