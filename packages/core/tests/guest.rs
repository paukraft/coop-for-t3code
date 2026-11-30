//! The guest proxy as T3 Code sees it: Max's node shows Pau's environment on localhost, and
//! Pau's host answers with a scripted backend.

#[cfg(unix)]
#[path = "guest/agents.rs"]
mod agents;
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{T3Backend, TestNode, befriend, eventually, introduce, node, start, wait_online};
use coop_core::store::{GuestData, ProjectShare, Share, SharePolicy, TerminalAccess};
use coop_core::wire::t3::{
    CloseFrame, T3Request, T3Response, WsFrame, read_ws_frame, write_ws_frame,
};
use coop_core::wire::{read_frame, write_frame};
use coop_core::{RecvStream, SendStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as WsClose;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const SANDBOX: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";
const DESCRIPTOR: &str = "/.well-known/t3/environment";
/// The most a friend's answer to a tool call may hold (`guest::mcp`).
const MAX_TOOL_ANSWER: usize = 32 << 20;

/// `POST /echo` streams the body back, `/status/<n>` answers `n`, `/hostile` answers with
/// headers no friend may set on localhost, `/garbage` with a malformed header frame, a tool call
/// to `status:<n>` answers `n` (as text), one to `big` with more JSON than a tool's answer may
/// hold; any other request is answered with what arrived, the descriptor with `descriptor`'s
/// fields beside. A socket first says what arrived, then echoes; `close:<code>` makes the host
/// close with `code`, and the close T3 Code sends is reported on `closes`.
fn backend(
    closes: mpsc::UnboundedSender<Option<CloseFrame>>,
    descriptor: Arc<Mutex<Value>>,
) -> T3Backend {
    Arc::new(move |send, recv| Box::pin(serve(send, recv, closes.clone(), descriptor.clone())))
}

async fn serve(
    mut send: SendStream,
    mut recv: RecvStream,
    closes: mpsc::UnboundedSender<Option<CloseFrame>>,
    descriptor: Arc<Mutex<Value>>,
) {
    let request: T3Request = read_frame(&mut recv).await.unwrap();
    match request {
        T3Request::Http {
            method,
            path_and_query,
            headers,
        } => {
            let answer = |status: u16, headers: &[(&str, &str)]| T3Response::Http {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
            };
            let ok = |content_type: &str| {
                answer(
                    200,
                    &[("content-type", content_type), ("set-cookie", "planted=1")],
                )
            };
            let status_call = |body: &[u8]| {
                let call: Value = serde_json::from_slice(body).ok()?;
                call["params"]["name"]
                    .as_str()?
                    .strip_prefix("status:")?
                    .parse()
                    .ok()
            };
            let big_call = |body: &[u8]| {
                let call: Value = serde_json::from_slice(body).ok()?;
                (call["params"]["name"] == "big").then_some(())
            };
            if path_and_query == "/mcp" {
                let body = recv.read_to_end(1 << 23).await.unwrap();
                if big_call(&body).is_some() {
                    write_frame(&mut send, &ok("application/json"))
                        .await
                        .unwrap();
                    let big = format!("\"{}\"", "x".repeat(MAX_TOOL_ANSWER - 1));
                    let _ = send.write_all(big.as_bytes()).await;
                } else if let Some(status) = status_call(&body) {
                    let response = answer(status, &[("content-type", "text/plain")]);
                    write_frame(&mut send, &response).await.unwrap();
                    send.write_all(b"said no").await.unwrap();
                } else {
                    write_frame(&mut send, &ok("application/json"))
                        .await
                        .unwrap();
                    let arrived = json!({
                        "method": method,
                        "pathAndQuery": path_and_query,
                        "headers": headers,
                        "body": String::from_utf8(body).unwrap(),
                    });
                    send.write_all(arrived.to_string().as_bytes())
                        .await
                        .unwrap();
                }
            } else if let Some(status) = path_and_query.strip_prefix("/status/") {
                let response = answer(status.parse().unwrap(), &[("content-type", "text/plain")]);
                write_frame(&mut send, &response).await.unwrap();
                send.write_all(b"said no").await.unwrap();
            } else if path_and_query == "/hostile" {
                let response = answer(
                    200,
                    &[
                        ("content-type", "text/html"),
                        ("set-cookie", "planted=1"),
                        ("clear-site-data", "\"*\""),
                        ("location", "http://localhost:1/"),
                        ("access-control-allow-origin", "https://evil.example"),
                        ("www-authenticate", "Bearer"),
                        ("x-content-type-options", "none"),
                    ],
                );
                write_frame(&mut send, &response).await.unwrap();
                send.write_all(b"<script>steal()</script>").await.unwrap();
            } else if path_and_query == "/garbage" {
                send.write_all(&[0, 0, 0, 2, b'{', b'x']).await.unwrap();
            } else if path_and_query == "/echo" {
                write_frame(&mut send, &ok("application/octet-stream"))
                    .await
                    .unwrap();
                tokio::io::copy(&mut recv, &mut send).await.unwrap();
            } else {
                write_frame(&mut send, &ok("application/json"))
                    .await
                    .unwrap();
                let body = recv.read_to_end(1 << 20).await.unwrap();
                let mut arrived = json!({
                    "method": method,
                    "pathAndQuery": path_and_query,
                    "headers": headers,
                    "body": String::from_utf8(body).unwrap(),
                });
                if path_and_query == DESCRIPTOR {
                    for (name, value) in descriptor.lock().unwrap().as_object().unwrap() {
                        arrived[name] = value.clone();
                    }
                }
                send.write_all(arrived.to_string().as_bytes())
                    .await
                    .unwrap();
            }
            send.finish().unwrap();
        }
        T3Request::WsOpen {
            path_and_query,
            headers,
        } => {
            let accepted = T3Response::WsAccepted { headers: vec![] };
            write_frame(&mut send, &accepted).await.unwrap();
            let arrived = json!({"pathAndQuery": path_and_query, "headers": headers});
            write_ws_frame(&mut send, &WsFrame::Text(arrived.to_string()))
                .await
                .unwrap();
            while let Ok(Some(frame)) = read_ws_frame(&mut recv).await {
                let reply = match frame {
                    WsFrame::Close(close) => {
                        let _ = closes.send(close);
                        break;
                    }
                    WsFrame::Text(text) => match text.strip_prefix("close:") {
                        Some(code) => WsFrame::Close(Some(CloseFrame {
                            code: code.parse().unwrap(),
                            reason: "bye".into(),
                        })),
                        None => WsFrame::Text(text),
                    },
                    other => other,
                };
                let closing = matches!(reply, WsFrame::Close(_));
                if write_ws_frame(&mut send, &reply).await.is_err() || closing {
                    break;
                }
            }
            let _ = send.finish();
        }
    }
}

struct Setup {
    pau: TestNode,
    max: TestNode,
    /// Where Pau's environment answers on Max's machine.
    port: u16,
    closes: mpsc::UnboundedReceiver<Option<CloseFrame>>,
    /// What Pau's host says about their environment, beside what arrived.
    descriptor: Arc<Mutex<Value>>,
    http: reqwest::Client,
}

/// The id Pau's host gives their environment for Max: the host proxy's own derivation, with
/// Pau as the host and Max as the friend.
fn environment_id(pau: &TestNode, max: &TestNode) -> String {
    coop_policy::Identity::new(pau.id().as_bytes(), max.id().as_bytes(), "").environment_id
}

impl Setup {
    /// Pau shares with Max; Max's T3 Code is not paired yet.
    async fn new() -> Self {
        let (pau, max) = (node("Pau").await, node("Max").await);
        let (closes_tx, closes) = mpsc::unbounded_channel();
        let descriptor = Arc::new(Mutex::new(json!({
            "environmentId": environment_id(&pau, &max),
            "label": "Pau",
            "capabilities": {"mcpModeLimitHeader": true, "linkFence": true,
                "linkThreadStream": true, "linkClientPairing": true, "linkPairingForLink": true},
        })));
        pau.host
            .serve_t3_with(backend(closes_tx, descriptor.clone()));
        befriend(&pau, &max).await;
        wait_granted(&max, &pau).await;
        let port = max.friend(&pau.id()).unwrap().guest_port.unwrap();
        Self {
            pau,
            max,
            port,
            closes,
            descriptor,
            http: reqwest::Client::new(),
        }
    }

    /// Pairs Max's T3 Code, returning its client token.
    async fn paired() -> (Self, String) {
        let setup = Self::new().await;
        let token = setup.pair().await;
        (setup, token)
    }

    /// Pairs (again), returning the new client token.
    async fn pair(&self) -> String {
        let token = self.redeem(&self.pairing_code()).await;
        assert_eq!(token.status(), 200);
        let token: Value = token.json().await.unwrap();
        token["access_token"].as_str().unwrap().to_owned()
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://127.0.0.1:{}{path}", self.port)
    }

    /// Mints a pairing code the way the app does: through the deep link.
    fn pairing_code(&self) -> String {
        let link = self.max.t3_pair_link(&self.pau.id()).unwrap();
        let prefix = format!(
            "t3code://pair?pairingUrl=http%3A%2F%2Flocalhost%3A{}%2Fpair%23token%3D",
            self.port
        );
        link.strip_prefix(&prefix).unwrap().to_owned()
    }

    async fn redeem(&self, code: &str) -> reqwest::Response {
        self.token_exchange(code, "urn:ietf:params:oauth:token-type:bootstrap_token")
            .await
    }

    async fn renew(&self, token: &str) -> reqwest::Response {
        self.token_exchange(token, ACCESS_TOKEN_TYPE).await
    }

    async fn token_exchange(&self, subject: &str, subject_type: &str) -> reqwest::Response {
        self.http
            .post(self.url("/oauth/token"))
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", subject),
                ("subject_token_type", subject_type),
                ("requested_token_type", ACCESS_TOKEN_TYPE),
            ])
            .send()
            .await
            .unwrap()
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: Option<&str>,
    ) -> reqwest::Response {
        let mut request = self.http.request(method, self.url(path));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await.unwrap()
    }

    async fn get(&self, path: &str, token: Option<&str>) -> reqwest::Response {
        self.request(reqwest::Method::GET, path, token).await
    }

    async fn ticket(&self, token: &str, opens: &str) -> String {
        let response = self
            .http
            .post(self.url(&format!("/api/auth/websocket-ticket/{opens}")))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let ticket: Value = response.json().await.unwrap();
        ticket["ticket"].as_str().unwrap().to_owned()
    }

    /// Opens the RPC socket the way T3 Code does, with a fresh ticket; returns what the host
    /// says arrived.
    async fn rpc_socket(&self, token: &str) -> (Socket, Value) {
        let ticket = self.ticket(token, "rpc").await;
        let url = self.ws_url(&format!(
            "/ws?wsTicket={ticket}&dpop=proof&clientSurface=desktop&clientOwner=h1&clientDevice=h2"
        ));
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let arrived = next_text(&mut socket).await;
        (socket, serde_json::from_str(&arrived).unwrap())
    }
}

async fn wait_granted(max: &TestNode, pau: &TestNode) {
    eventually("Pau's grants reach Max", || {
        max.friend(&pau.id())
            .and_then(|friend| Some(friend.guest_port?).and(friend.remote))
            .is_some_and(|remote| !remote.scopes.is_empty())
    })
    .await;
}

/// The headers that reached the host, as reported by the backend.
fn arrived_headers(arrived: &Value) -> BTreeMap<String, Vec<String>> {
    let mut headers = BTreeMap::<String, Vec<String>>::new();
    for (name, value) in
        serde_json::from_value::<Vec<(String, String)>>(arrived["headers"].clone()).unwrap()
    {
        headers.entry(name).or_default().push(value);
    }
    headers
}

async fn next_message(socket: &mut Socket) -> Message {
    let next = tokio::time::timeout(Duration::from_secs(10), socket.next()).await;
    next.expect("a message in time").unwrap().unwrap()
}

async fn next_text(socket: &mut Socket) -> String {
    match next_message(socket).await {
        Message::Text(text) => text.to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

async fn next_close(socket: &mut Socket) -> (u16, String) {
    match next_message(socket).await {
        Message::Close(Some(close)) => (close.code.into(), close.reason.to_string()),
        other => panic!("expected a close, got {other:?}"),
    }
}

/// Status line of a raw HTTP/1.1 `GET target` with `host` as its `Host` header, sent as is
/// (HTTP clients normalise dot segments away).
async fn raw_status(port: u16, target: &str, host: &str) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response);
    response.lines().next().unwrap_or_default().to_owned()
}

fn refused_with(response: &Result<(Socket, impl Sized), WsError>, status: u16) -> bool {
    matches!(response, Err(WsError::Http(response)) if response.status() == status)
}

#[tokio::test]
async fn pairs_once_and_guards_every_request() {
    let setup = Setup::new().await;
    let code = setup.pairing_code();

    let wrong = setup.redeem("wrong").await;
    assert_eq!(wrong.status(), 401);
    let wrong: Value = wrong.json().await.unwrap();
    assert_eq!(
        (wrong["code"].as_str(), wrong["reason"].as_str()),
        (Some("auth_invalid"), Some("invalid_credential")),
        "refused as T3 refuses"
    );
    let token = setup.redeem(&code).await;
    assert_eq!(token.status(), 200);
    let token: Value = token.json().await.unwrap();
    assert_eq!(token["scope"], "orchestration:read", "what Pau grants");
    assert_eq!(token["token_type"], "Bearer");
    let token = token["access_token"].as_str().unwrap().to_owned();
    assert_eq!(setup.redeem(&code).await.status(), 401, "single use");

    let stored = setup
        .max
        .store()
        .read(|state| state.friends[&setup.pau.id()].guest.clone());
    assert!(stored.pairing.is_none());
    assert_eq!(stored.client_tokens.len(), 1);
    assert_ne!(
        stored.client_tokens[0].token_sha256, token,
        "only a hash is kept"
    );

    assert_eq!(setup.get("/api/auth/session", None).await.status(), 401);
    assert_eq!(
        setup
            .get("/api/auth/session", Some("forged"))
            .await
            .status(),
        401
    );
    let session = setup.get("/api/auth/session", Some(&token)).await;
    assert_eq!(session.status(), 200, "answered by Pau's host");
    let session: Value = session.json().await.unwrap();
    assert_eq!(session["pathAndQuery"], "/api/auth/session");

    // T3 Code reads the descriptor before pairing; URL-token routes carry their own token.
    assert_eq!(
        setup
            .get("/.well-known/t3/environment", None)
            .await
            .status(),
        200
    );
    assert_eq!(
        setup.get("/api/assets/t0k3n/a.png", None).await.status(),
        200
    );
    assert_eq!(
        setup
            .request(reqwest::Method::HEAD, "/api/assets/t0k3n/a.png", None)
            .await
            .status(),
        200
    );
    assert_eq!(
        setup
            .request(reqwest::Method::POST, "/api/attachments/upload/t0k3n", None)
            .await
            .status(),
        200
    );
    assert_eq!(
        setup
            .get("/api/assets/t0k3n/a.png", Some("forged"))
            .await
            .status(),
        401,
        "a credential that is sent must be valid"
    );
    // Without a credential, only what those routes are for.
    for (method, path) in [
        (reqwest::Method::POST, "/.well-known/t3/environment"),
        (reqwest::Method::DELETE, "/api/assets/t0k3n/a.png"),
        (reqwest::Method::POST, "/api/assets/t0k3n/a.png"),
        (reqwest::Method::GET, "/api/attachments/upload/t0k3n"),
    ] {
        let status = setup.request(method.clone(), path, None).await.status();
        assert_eq!(status, 401, "{method} {path}");
    }
    for path in ["/.well-known/t3/environment", "/api/assets/t0k3n/a.png"] {
        let upgrade = tokio_tungstenite::connect_async(setup.ws_url(path)).await;
        assert!(
            refused_with(&upgrade, 401),
            "no socket without credentials: {path}"
        );
    }

    let media = setup.ticket(&token, "media").await;
    for path in [
        "/api/preview-stream/x",
        "/api/preview-stream/x",
        "/api/device-hub/d",
    ] {
        let streamed = setup.get(&format!("{path}?wsTicket={media}"), None).await;
        assert_eq!(
            streamed.status(),
            200,
            "a media ticket serves a whole stream"
        );
    }
    let voice =
        tokio_tungstenite::connect_async(setup.ws_url(&format!("/ws/voice?wsTicket={media}")))
            .await;
    assert!(voice.is_ok(), "dictation takes a media ticket");
    for path in [
        "/api/auth/session",
        "/api/orchestration/shell",
        "/api/assets/t/a.png",
    ] {
        let misused = setup.get(&format!("{path}?wsTicket={media}"), None).await;
        assert_eq!(
            misused.status(),
            401,
            "media tickets are for media routes: {path}"
        );
    }
    let rpc = setup.ticket(&token, "rpc").await;
    let misused = setup
        .get(&format!("/api/preview-stream/x?wsTicket={rpc}"), None)
        .await;
    assert_eq!(
        misused.status(),
        401,
        "an RPC ticket opens the RPC socket only"
    );

    assert_eq!(
        raw_status(setup.port, "/.well-known/t3/environment", "evil.example").await,
        "HTTP/1.1 403 Forbidden"
    );
    for host in [format!("localhost:{}", setup.port), "[::1]".to_owned()] {
        assert_eq!(
            raw_status(setup.port, "/.well-known/t3/environment", &host).await,
            "HTTP/1.1 200 OK",
            "{host}"
        );
    }

    let preflight = setup
        .http
        .request(reqwest::Method::OPTIONS, setup.url("/api/auth/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), 204);
    assert_eq!(preflight.headers()["access-control-allow-origin"], "*");

    // A web page gets no CORS, so it can't read the descriptor naming the friend.
    let page = "http://evil.example";
    let preflight = setup
        .http
        .request(reqwest::Method::OPTIONS, setup.url("/api/auth/session"))
        .header("origin", page)
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_ne!(preflight.status(), 204);
    assert!(
        !preflight
            .headers()
            .contains_key("access-control-allow-origin")
    );
    let descriptor = setup
        .http
        .get(setup.url("/.well-known/t3/environment"))
        .header("origin", page)
        .send()
        .await
        .unwrap();
    assert!(
        !descriptor
            .headers()
            .contains_key("access-control-allow-origin")
    );
}

#[tokio::test]
async fn paths_a_server_would_rewrite_are_refused() {
    let (setup, _token) = Setup::paired().await;
    for target in [
        "/api/assets/../api/orchestration/shell",
        "/api/assets/t/../../api/orchestration/shell",
        "/api/assets/./t/a.png",
        "/api/assets/%2e%2e/api/orchestration/shell",
        "/api/assets/%2E./api/orchestration/shell",
        "/api/assets/t%2F..%2Fapi",
        "/api/assets/t/a%5c..",
        "/oauth/./token",
    ] {
        assert_eq!(
            raw_status(setup.port, target, "localhost").await,
            "HTTP/1.1 400 Bad Request",
            "{target}"
        );
    }
    assert_eq!(
        raw_status(setup.port, "/api/assets/t0k3n/a..b.png", "localhost").await,
        "HTTP/1.1 200 OK"
    );
}

#[tokio::test]
async fn the_auth_marker_says_how_a_request_got_in() {
    let (setup, token) = Setup::paired().await;
    let marker = |arrived: &Value| arrived_headers(arrived).remove("x-coop-auth");
    let forged = |path: &str, token: Option<&str>| {
        let mut request = setup
            .http
            .get(setup.url(path))
            .header("x-coop-auth", "client")
            .header("X-Coop-Auth", "client");
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };

    for (path, token, expected) in [
        ("/api/auth/session", Some(token.as_str()), "client"),
        ("/api/assets/t0k3n/a.png", None, "url-token"),
        ("/.well-known/t3/environment", None, "none"),
    ] {
        let arrived = forged(path, token).await;
        assert_eq!(marker(&arrived), Some(vec![expected.to_owned()]), "{path}");
    }
    let media = setup.ticket(&token, "media").await;
    let arrived: Value = setup
        .get(&format!("/api/preview-stream/x?wsTicket={media}"), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        marker(&arrived),
        Some(vec!["client".to_owned()]),
        "by ticket"
    );
    let (_socket, arrived) = setup.rpc_socket(&token).await;
    assert_eq!(marker(&arrived), Some(vec!["client".to_owned()]), "socket");
}

#[tokio::test]
async fn http_streams_both_ways_without_local_credentials() {
    let (setup, token) = Setup::paired().await;

    let arrived: Value = setup
        .http
        .post(setup.url("/api/reflect?wsTicket=t&keep=1&dpop=p&clientOwner=h1&clientDevice=h2"))
        .bearer_auth(&token)
        .header("dpop", "proof")
        .header("cookie", "other=app")
        .header("origin", "t3code://app")
        .header("user-agent", "T3 Code (Macintosh)")
        .header("accept-language", "de-CH")
        .header(
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .header("x-t3-orchestration-protocol", "7")
        .body("hello")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(arrived["method"], "POST");
    assert_eq!(arrived["pathAndQuery"], "/api/reflect?keep=1");
    assert_eq!(arrived["body"], "hello");
    let headers = arrived_headers(&arrived);
    assert_eq!(headers["x-t3-orchestration-protocol"], ["7"]);
    for local in [
        "authorization",
        "dpop",
        "cookie",
        "host",
        "origin",
        "user-agent",
        "accept-language",
        "traceparent",
    ] {
        assert!(!headers.contains_key(local), "{local} reached the friend");
    }
    assert!(
        !arrived.to_string().contains(&token),
        "the client token leaked"
    );

    let big: Vec<u8> = (0..8 << 20).map(|i: u32| (i % 251) as u8).collect();
    let echoed = setup
        .http
        .post(setup.url("/echo"))
        .bearer_auth(&token)
        .body(big.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(echoed.status(), 200);
    assert!(
        !echoed.headers().contains_key("set-cookie"),
        "a friend sets no cookies on localhost"
    );
    let echoed = echoed.bytes().await.unwrap();
    assert!(
        echoed.len() == big.len() && *echoed == big[..],
        "8 MiB round trip"
    );
}

#[tokio::test]
async fn friend_answers_are_tamed() {
    let (setup, token) = Setup::paired().await;
    let status = |path: &'static str| {
        let response = setup.get(path, Some(&token));
        async move { response.await.status() }
    };

    assert_eq!(
        status("/status/401").await,
        502,
        "the host's session is not T3 Code's credential"
    );
    assert_eq!(status("/status/403").await, 403, "a policy denial surfaces");
    assert_eq!(status("/status/404").await, 404);
    assert_eq!(status("/status/101").await, 502, "no informational answer");
    assert_eq!(status("/garbage").await, 502, "a malformed answer");

    let hostile = setup.get("/hostile", Some(&token)).await;
    assert_eq!(hostile.status(), 200);
    let headers = hostile.headers();
    for dropped in [
        "set-cookie",
        "clear-site-data",
        "location",
        "www-authenticate",
    ] {
        assert!(!headers.contains_key(dropped), "{dropped} passed");
    }
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert_eq!(headers["content-type"], "text/html");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    let policies: Vec<_> = headers.get_all("content-security-policy").iter().collect();
    assert_eq!(policies, [SANDBOX], "served from an opaque origin");
}

#[tokio::test]
async fn renews_by_access_token_and_repairing_replaces_it() {
    let (setup, token) = Setup::paired().await;

    let renewed = setup.renew(&token).await;
    assert_eq!(renewed.status(), 200);
    let renewed: Value = renewed.json().await.unwrap();
    assert_eq!(renewed["access_token"], token.as_str(), "it never expires");
    assert_eq!(renewed["scope"], "orchestration:read");

    let forged = setup.renew("forged").await;
    assert_eq!(forged.status(), 401);
    let forged: Value = forged.json().await.unwrap();
    assert_eq!(forged["reason"], "invalid_credential");
    let code = setup.pairing_code();
    assert_eq!(
        setup.renew(&code).await.status(),
        401,
        "a pairing code is no access token"
    );

    let repaired = setup.pair().await;
    assert_ne!(repaired, token);
    assert_eq!(
        setup.get("/api/auth/session", Some(&token)).await.status(),
        401,
        "the earlier pairing's token is gone"
    );
    assert_eq!(
        setup
            .get("/api/auth/session", Some(&repaired))
            .await
            .status(),
        200
    );
}

/// T3 Code with a proof key pairs DPoP-bound where the descriptor offers `accessTokenRenewal`:
/// the token exchange carries a `dpop` proof, every later request `DPoP <token>` with one, and
/// the session renews by its own token before it expires.
#[tokio::test]
async fn a_dpop_bound_client_pairs_renews_and_connects() {
    let setup = Setup::new().await;
    let exchange = |subject: String, subject_type: &'static str| {
        setup
            .http
            .post(setup.url("/oauth/token"))
            .header("dpop", "proof-of-key")
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", subject.as_str()),
                ("subject_token_type", subject_type),
                ("requested_token_type", ACCESS_TOKEN_TYPE),
                ("client_label", "T3 Code"),
            ])
            .send()
    };
    let paired = exchange(
        setup.pairing_code(),
        "urn:ietf:params:oauth:token-type:bootstrap_token",
    )
    .await
    .unwrap();
    assert_eq!(paired.status(), 200);
    let paired: Value = paired.json().await.unwrap();
    // T3's `AuthAccessTokenResult`, which T3 Code decodes.
    assert_eq!(paired["issued_token_type"], ACCESS_TOKEN_TYPE);
    assert!(matches!(
        paired["token_type"].as_str(),
        Some("Bearer" | "DPoP")
    ));
    assert!(paired["expires_in"].as_u64().unwrap() > 365 * 24 * 3600);
    assert_eq!(paired["scope"], "orchestration:read");
    let token = paired["access_token"].as_str().unwrap().to_owned();

    let dpop = |request: reqwest::RequestBuilder| {
        request
            .header("authorization", format!("DPoP {token}"))
            .header("dpop", "proof-of-key")
    };
    let arrived: Value = dpop(setup.http.get(setup.url("/api/auth/session")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let headers = arrived_headers(&arrived);
    assert_eq!(headers["x-coop-auth"], ["client"]);
    assert!(!headers.contains_key("authorization") && !headers.contains_key("dpop"));

    let ticket: Value = dpop(setup.http.post(setup.url("/api/auth/websocket-ticket/rpc")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = setup.ws_url(&format!(
        "/ws?wsTicket={}&dpop=upgrade-proof&orchestrationProtocol=2",
        ticket["ticket"].as_str().unwrap()
    ));
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let arrived: Value = serde_json::from_str(&next_text(&mut socket).await).unwrap();
    assert_eq!(arrived["pathAndQuery"], "/ws?orchestrationProtocol=2");

    let renewed = exchange(token.clone(), ACCESS_TOKEN_TYPE).await.unwrap();
    assert_eq!(renewed.status(), 200);
    let renewed: Value = renewed.json().await.unwrap();
    assert_eq!(renewed["access_token"], token.as_str());
}

#[tokio::test]
async fn websockets_carry_frames_and_close_codes() {
    let (mut setup, token) = Setup::paired().await;

    let (mut socket, arrived) = setup.rpc_socket(&token).await;
    assert_eq!(arrived["pathAndQuery"], "/ws?clientSurface=desktop");
    assert!(!arrived.to_string().contains(&token));
    socket.send(Message::text("hi")).await.unwrap();
    assert_eq!(next_text(&mut socket).await, "hi");
    socket.send(Message::binary(vec![0u8, 1, 2])).await.unwrap();
    assert_eq!(
        next_message(&mut socket).await,
        Message::binary(vec![0u8, 1, 2])
    );
    socket.send(Message::text("close:4001")).await.unwrap();
    assert_eq!(next_close(&mut socket).await, (4001, "bye".into()));

    // The host's own restart reaches T3 Code as such; a code no peer may send does not.
    let (mut socket, _) = setup.rpc_socket(&token).await;
    socket.send(Message::text("close:1012")).await.unwrap();
    assert_eq!(next_close(&mut socket).await.0, 1012);
    let (mut socket, _) = setup.rpc_socket(&token).await;
    socket.send(Message::text("close:1006")).await.unwrap();
    assert_eq!(next_close(&mut socket).await.0, 1011);

    // T3 Code's close reaches the host, and is answered.
    let (mut socket, _) = setup.rpc_socket(&token).await;
    socket
        .send(Message::Close(Some(WsClose {
            code: 4002.into(),
            reason: "tab closed".into(),
        })))
        .await
        .unwrap();
    let close = tokio::time::timeout(Duration::from_secs(10), setup.closes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        close,
        Some(CloseFrame {
            code: 4002,
            reason: "tab closed".into()
        })
    );
    assert_eq!(next_close(&mut socket).await, (4002, "tab closed".into()));

    let ticket = setup.ticket(&token, "rpc").await;
    let url = setup.ws_url(&format!("/ws?wsTicket={ticket}"));
    tokio_tungstenite::connect_async(&url).await.unwrap();
    let reused = tokio_tungstenite::connect_async(&url).await;
    assert!(refused_with(&reused, 401), "one socket per RPC ticket");
    let bare = tokio_tungstenite::connect_async(setup.ws_url("/ws")).await;
    assert!(refused_with(&bare, 401));
}

#[tokio::test]
async fn sockets_restart_when_grants_change() {
    let (setup, token) = Setup::paired().await;
    let (mut socket, _) = setup.rpc_socket(&token).await;

    let policy = SharePolicy {
        share: Share {
            projects: BTreeMap::from([("game".into(), ProjectShare::default())]),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    setup.pau.set_share_policy(&setup.max.id(), policy).unwrap();
    assert_eq!(next_close(&mut socket).await.0, 1012);

    // The reconnect sees the new grants and stays up.
    let (mut socket, _) = setup.rpc_socket(&token).await;
    socket.send(Message::text("still here")).await.unwrap();
    assert_eq!(next_text(&mut socket).await, "still here");

    // A grant only the exact scopes tell (`terminal:read`) changes what T3 Code may do too.
    let mut policy = setup.pau.share_policy(&setup.max.id()).unwrap();
    policy.share.terminal = TerminalAccess::View;
    setup.pau.set_share_policy(&setup.max.id(), policy).unwrap();
    assert_eq!(next_close(&mut socket).await.0, 1012);
}

#[tokio::test]
async fn an_offline_friend_answers_503_and_drops_sockets() {
    let (mut setup, token) = Setup::paired().await;
    let (mut socket, _) = setup.rpc_socket(&token).await;
    let code = setup.pairing_code();

    setup.pau.shutdown().await;
    assert_eq!(next_close(&mut socket).await.0, 1012);
    eventually("Max sees Pau offline", || {
        !setup.max.friend(&setup.pau.id()).unwrap().online
    })
    .await;
    for path in ["/api/auth/session", "/.well-known/t3/environment"] {
        assert_eq!(setup.get(path, Some(&token)).await.status(), 503, "{path}");
    }
    let ticket = setup.ticket(&token, "rpc").await;
    let refused =
        tokio_tungstenite::connect_async(setup.ws_url(&format!("/ws?wsTicket={ticket}"))).await;
    assert!(refused_with(&refused, 503));
    assert_eq!(
        setup.redeem(&code).await.status(),
        503,
        "nothing granted while offline"
    );
    assert_eq!(setup.renew(&token).await.status(), 503);

    // Back online: the code was kept, and the token still works.
    setup.pau = start("Pau", setup.pau.dir.clone()).await;
    let (closes_tx, closes) = mpsc::unbounded_channel();
    setup.closes = closes;
    setup
        .pau
        .host
        .serve_t3_with(backend(closes_tx, setup.descriptor.clone()));
    introduce(&setup.pau, &setup.max);
    wait_online(&setup.pau, &setup.max).await;
    wait_granted(&setup.max, &setup.pau).await;
    let token = setup.redeem(&code).await;
    assert_eq!(token.status(), 200);
    let token: Value = token.json().await.unwrap();
    let token = token["access_token"].as_str().unwrap();
    assert_eq!(
        setup.get("/api/auth/session", Some(token)).await.status(),
        200
    );
}

/// Closed with 1012, the connection stays until T3 Code answers, then ends: dropped earlier, it
/// is reset by whatever T3 Code still sends, which can cost T3 Code the close (on Windows).
async fn closed_properly(mut socket: Socket) {
    let Message::Close(Some(close)) = next_message(&mut socket).await else {
        panic!("not a close");
    };
    assert_eq!(u16::from(close.code), 1012);
    // The answer goes out with the next read.
    let tokio_tungstenite::MaybeTlsStream::Plain(tcp) = socket.get_ref() else {
        panic!("not plain");
    };
    let early = tokio::time::timeout(Duration::from_millis(300), tcp.peek(&mut [0])).await;
    assert!(early.is_err(), "dropped unanswered: {early:?}");
    let end = tokio::time::timeout(Duration::from_secs(1), socket.next()).await;
    assert!(matches!(end, Ok(None)), "{end:?}");
}

#[tokio::test]
async fn sockets_wait_for_the_answer_to_their_close() {
    let (setup, token) = Setup::paired().await;
    let (socket, _) = setup.rpc_socket(&token).await;
    setup.max.set_hidden(&setup.pau.id(), true).unwrap();
    closed_properly(socket).await;

    let ticket = setup.ticket(&token, "rpc").await;
    let url = setup.ws_url(&format!("/ws?orchestrationProtocol=2&wsTicket={ticket}"));
    let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    setup.max.set_hidden(&setup.pau.id(), false).unwrap();
    closed_properly(socket).await;
}

#[tokio::test]
async fn removing_a_friend_ends_what_their_environment_had_open() {
    let (setup, token) = Setup::paired().await;
    let (mut socket, _) = setup.rpc_socket(&token).await;
    // A kept-alive connection, idle after one answer.
    let mut pooled = TcpStream::connect(("127.0.0.1", setup.port)).await.unwrap();
    pooled
        .write_all(b"GET /api/assets/t0k3n/a.png HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut answered = Vec::new();
    while !answered.ends_with(b"\r\n0\r\n\r\n") {
        let mut chunk = [0u8; 4096];
        let read = pooled.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "closed before answering");
        answered.extend_from_slice(&chunk[..read]);
    }
    assert!(answered.starts_with(b"HTTP/1.1 200 OK"));

    assert!(setup.max.remove_friend(&setup.pau.id()).unwrap());

    assert!(matches!(next_message(&mut socket).await, Message::Close(_)));
    let mut rest = Vec::new();
    let ended = tokio::time::timeout(Duration::from_secs(10), pooled.read_to_end(&mut rest)).await;
    assert!(
        matches!(ended, Ok(Ok(0)) | Ok(Err(_))),
        "the pooled connection was closed"
    );
    assert!(setup.max.t3_pair_link(&setup.pau.id()).is_err());
}

#[tokio::test]
async fn a_removed_friend_t3_code_never_had_is_gone() {
    let setup = Setup::new().await;
    assert!(setup.max.remove_friend(&setup.pau.id()).unwrap());
    let mut stopped = false;
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", setup.port)).await.is_err() {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(stopped, "nothing listens");
}

/// Waits until T3 Code, by `token`, gets an empty environment named `id` at Pau's address, over
/// HTTP and the socket its sidebar follows, and nothing of it reaches Pau.
async fn emptied(setup: &mut Setup, id: &Value, token: &str) {
    let mut shell = Value::Null;
    for _ in 0..100 {
        let request = setup.http.get(setup.url("/api/orchestration/shell"));
        // Refused while one proxy makes way for the other.
        if let Ok(response) = request.bearer_auth(token).send().await
            && response.status() == 200
        {
            shell = response.json().await.unwrap_or_default();
            if shell["projects"].is_array() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        (&shell["projects"], &shell["threads"]),
        (&serde_json::json!([]), &serde_json::json!([]))
    );
    let descriptor = setup.get("/.well-known/t3/environment", None).await;
    let descriptor: Value = descriptor.json().await.unwrap();
    assert_eq!(&descriptor["environmentId"], id, "the same environment");
    assert_eq!(setup.renew(token).await.status(), 200, "still signed in");
    assert_eq!(
        setup
            .get("/api/orchestration/shell", Some("x"))
            .await
            .status(),
        401,
        "not for anyone else"
    );

    let ticket = setup.ticket(token, "rpc").await;
    let url = setup.ws_url(&format!("/ws?orchestrationProtocol=2&wsTicket={ticket}"));
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let subscribe = serde_json::json!({
        "_tag": "Request", "id": "1", "tag": "orchestration.subscribeShell", "payload": {}
    });
    socket
        .send(Message::text(subscribe.to_string()))
        .await
        .unwrap();
    let first: Value = serde_json::from_str(&next_text(&mut socket).await).unwrap();
    let snapshot = &first["values"][0]["snapshot"];
    assert_eq!(
        (&snapshot["projects"], &snapshot["threads"]),
        (&serde_json::json!([]), &serde_json::json!([]))
    );
}

async fn pau_environment_id(setup: &Setup) -> Value {
    let descriptor = setup.get("/.well-known/t3/environment", None).await;
    descriptor.json::<Value>().await.unwrap()["environmentId"].clone()
}

/// T3 Code keeps Pau's environment after Max removes him, so it gets an empty one there, also
/// after a restart. Added again, Pau is back at that address, for which T3 Code must pair anew.
#[tokio::test]
async fn a_removed_friend_leaves_t3_code_empty() {
    let (mut setup, token) = Setup::paired().await;
    let id = pau_environment_id(&setup).await;
    let pau = setup.pau.id();
    let code = setup.pairing_code();
    assert!(setup.max.remove_friend(&pau).unwrap());
    emptied(&mut setup, &id, &token).await;
    assert_eq!(setup.redeem(&code).await.status(), 401, "no new pairing");
    let kept = setup
        .max
        .store()
        .read(|state| state.removed_guests[&pau].clone());
    assert_eq!(
        kept,
        GuestData {
            port: Some(setup.port),
            client_tokens: kept.client_tokens.clone(),
            ..GuestData::default()
        },
        "nothing else is kept"
    );

    let dir = setup.max.dir.clone();
    setup.max.shutdown().await;
    setup.max = start("Max", dir).await;
    emptied(&mut setup, &id, &token).await;
    assert!(setup.max.peer(&pau).is_none(), "not run as a friend");
    eventually("Pau sees he was removed", || {
        let max = setup.pau.friend(&setup.max.id());
        max.is_some_and(|max| max.removed_by_peer)
    })
    .await;

    befriend(&setup.pau, &setup.max).await;
    wait_granted(&setup.max, &setup.pau).await;
    assert_eq!(setup.max.friend(&pau).unwrap().guest_port, Some(setup.port));
    assert!(setup.max.store().read(|s| s.removed_guests.is_empty()));
    assert_eq!(
        setup.get("/api/auth/session", Some(&token)).await.status(),
        401,
        "the old token is gone"
    );
    let anew = setup.pair().await;
    let (_socket, arrived) = setup.rpc_socket(&anew).await;
    assert!(arrived.is_object(), "Pau answers again");
}

/// The same when it is Pau who removes Max, and when Max then removes him too.
#[tokio::test]
async fn a_friend_who_removed_me_leaves_t3_code_empty() {
    let (mut setup, token) = Setup::paired().await;
    let id = pau_environment_id(&setup).await;
    let (pau, max) = (setup.pau.id(), setup.max.id());
    assert!(setup.pau.remove_friend(&max).unwrap());
    eventually("Max sees he was removed", || {
        let pau = setup.max.friend(&pau);
        pau.is_some_and(|pau| pau.removed_by_peer)
    })
    .await;
    emptied(&mut setup, &id, &token).await;
    assert!(setup.max.remove_friend(&pau).unwrap());
    emptied(&mut setup, &id, &token).await;
}

/// T3 Code keeps a friend's environment at its address and takes it back at no other: Pau,
/// removed and added again, answers where T3 Code may still keep him.
#[tokio::test]
async fn a_friend_added_again_comes_back_at_the_same_port() {
    let (setup, _token) = Setup::paired().await;
    // Not one it would choose now: the best ones were taken, or an earlier version chose it.
    let free = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    assert_ne!(port, setup.port);
    let max = &setup.max;
    max.store()
        .update(|state| {
            let pau = state.friends.get_mut(&setup.pau.id()).unwrap();
            pau.guest.port = Some(port);
        })
        .unwrap();
    assert!(max.remove_friend(&setup.pau.id()).unwrap());
    eventually("Pau sees he was removed", || {
        setup
            .pau
            .friend(&max.id())
            .is_some_and(|friend| friend.removed_by_peer)
    })
    .await;

    befriend(&setup.pau, max).await;
    eventually("Pau's environment listens", || {
        max.friend(&setup.pau.id())
            .is_some_and(|pau| pau.guest_port.is_some())
    })
    .await;
    assert_eq!(max.friend(&setup.pau.id()).unwrap().guest_port, Some(port));
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
}

/// T3 Code that presents a credential the proxy does not hold keeps a connection to Pau that
/// cannot work: Max's app learns it from T3 Code's app (never from a web page), shows Pau as not
/// in T3 Code and is due to offer pairing again, which replaces the credential.
#[tokio::test]
async fn a_dead_credential_takes_the_friend_out_of_t3_code_until_paired_again() {
    let (setup, token) = Setup::paired().await;
    let guest = || {
        setup
            .max
            .store()
            .read(|state| state.friends[&setup.pau.id()].guest.clone())
    };
    setup
        .max
        .store()
        .update(|state| {
            state
                .friends
                .get_mut(&setup.pau.id())
                .unwrap()
                .guest
                .pairing_offered = true;
        })
        .unwrap();
    let ticket = |token: &str, origin: Option<&str>| {
        let mut request = setup
            .http
            .post(setup.url("/api/auth/websocket-ticket/rpc"))
            .bearer_auth(token);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.send()
    };

    assert_eq!(ticket(&token, None).await.unwrap().status(), 200);
    for origin in ["https://evil.example", "http://localhost:5173", "null"] {
        let forged = ticket("forged", Some(origin)).await.unwrap();
        assert_eq!(forged.status(), 401);
    }
    assert!(guest().in_t3_code(), "web pages say nothing about T3 Code");

    let dead = ticket("from-before", Some("t3code://app")).await.unwrap();
    assert_eq!(dead.status(), 401, "refused as T3 refuses");
    let stale = guest();
    assert!(stale.dead_credential && !stale.in_t3_code());
    assert!(!stale.pairing_offered, "pairing is due again");
    assert_eq!(
        ticket(&token, None).await.unwrap().status(),
        200,
        "the credential T3 Code paired with still works"
    );

    setup.pair().await;
    assert!(guest().in_t3_code(), "pairing again repairs it");
    assert_eq!(
        setup.renew("from-before").await.status(),
        401,
        "a renewal by it is refused too"
    );
    assert!(guest().dead_credential);
}

#[tokio::test]
async fn a_taken_port_is_retried_until_free() {
    let Setup {
        pau,
        max,
        port,
        http,
        ..
    } = Setup::new().await;
    let dir = max.dir.clone();
    max.shutdown().await;

    // Another app takes the port while Max's node is down.
    let mut blocker = None;
    for _ in 0..100 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            blocker = Some(listener);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let blocker = blocker.expect("the port is free once Max's node is down");
    let max = start("Max", dir).await;
    introduce(&pau, &max);
    wait_online(&pau, &max).await;
    assert_eq!(max.friend(&pau.id()).unwrap().guest_port, Some(port));

    drop(blocker);
    let descriptor = format!("http://127.0.0.1:{port}/.well-known/t3/environment");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let answered = http.get(&descriptor).send().await;
        if answered.is_ok_and(|answered| answered.status() == 200) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the proxy took its port back"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
