//! The host policy proxy end to end: Pau's node runs the real `HostProxy` in front of a mock
//! T3 Code server, Max's node the real guest proxy, and a plain HTTP/WebSocket client plays
//! Max's T3 Code against Max's localhost port.

#[cfg(unix)]
#[path = "host/agents.rs"]
mod agents;
mod common;
#[path = "host/mock.rs"]
mod mock;
#[path = "host/sessions.rs"]
mod sessions;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use common::{befriend, eventually, introduce, online, wait_online};
use coop_core::store::{
    ChatScope, GitAccess, OrganizeAccess, Preset, ProjectAccess, ProjectShare, Share, SharePolicy,
    ThreadId,
};
use coop_core::t3local::TOKEN_FILE;
use coop_core::transport::TransportConfig;
use coop_core::wire::t3::{T3Request, T3Response, WsFrame, read_ws_frame, write_ws_frame};
use coop_core::wire::tunnel::{TunnelRequest, TunnelResponse};
use coop_core::wire::{read_frame, write_frame};
use coop_core::{Alpn, DevServerSharing, Node, NodeConfig, RecvStream, SendStream};
use coop_policy::test_support::{everything, preset};
use futures_util::{SinkExt, StreamExt};
use mock::{ASSET, HOST_TOKEN, MockT3, UPLOAD};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const WAIT: Duration = Duration::from_secs(20);

/// Polls `check` until it yields, failing after [`WAIT`].
async fn until<T, F: Future<Output = Option<T>>>(what: &str, mut check: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A node with the default (real) host proxy, talking to the T3 Code server at `origin` with
/// the session in its token file.
async fn real_node(name: &str, origin: &str) -> (Node, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join(TOKEN_FILE), HOST_TOKEN).unwrap();
    let node = start_real(dir.path(), origin).await;
    node.set_display_name(name).unwrap();
    (node, dir)
}

/// Starts a [`real_node`] on its `dir` (again, for restarts).
async fn start_real(dir: &Path, origin: &str) -> Node {
    let mut config = NodeConfig::new(dir.join("data"));
    config.transport = TransportConfig::local();
    config.t3_home = dir.join("t3");
    config.t3_origin = Some(origin.to_owned());
    Node::start(config).await.unwrap()
}

/// Set for [`dev_server_process`] when [`DevServer`] runs it.
const DEV_SERVER_ENV: &str = "COOP_TEST_DEV_SERVER";

/// A dev server in its own process, as the host's scan sees one: this test binary again,
/// running only [`dev_server_process`] in `cwd`, started through a shell of its own (this
/// process also plays T3 Code's server, whose direct children are its sessions, never dev
/// servers). Stopped when dropped.
struct DevServer {
    child: Child,
    port: u16,
}

impl DevServer {
    fn start(cwd: &Path) -> Self {
        let mut child = dev_server_command(SHELL)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let port = stdout
            .lines()
            // After libtest's `test dev_server_process ... ` on the same line.
            .find_map(|line| line.unwrap().split_once("dev server on ")?.1.parse().ok())
            .expect("the dev server reports its port");
        Self { child, port }
    }
}

impl Drop for DevServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// [`DEV_SERVER_ENV`] for the shell that starts the server, which inherits its stdio.
const SHELL: &str = "shell";
const SERVER: &str = "server";

fn dev_server_command(role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "dev_server_process",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DEV_SERVER_ENV, role);
    command
}

/// Not a test of its own: the body of a [`DevServer`]. Echoes on a loopback port until its
/// stdin closes (also when the test that started it dies).
#[test]
fn dev_server_process() {
    match std::env::var(DEV_SERVER_ENV).as_deref() {
        Ok(SHELL) => {
            let _ = dev_server_command(SERVER).status();
            return;
        }
        Ok(SERVER) => {}
        _ => return,
    }
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    println!("dev server on {}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buffer = [0; 1024];
                while let Ok(read @ 1..) = socket.read(&mut buffer) {
                    if socket.write_all(&buffer[..read]).is_err() {
                        return;
                    }
                }
            });
        }
    });
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

fn share(level: Preset, chats: ChatScope) -> SharePolicy {
    share_with(preset(level), chats)
}

fn share_with(access: ProjectAccess, chats: ChatScope) -> SharePolicy {
    SharePolicy {
        paused: false,
        share: Share {
            projects: BTreeMap::from([("p-shared".to_owned(), ProjectShare { access, chats })]),
            share_dev_servers: true,
            ..Share::default()
        },
    }
}

fn selected(ids: &[&str]) -> ChatScope {
    ChatScope::Selected(ids.iter().copied().map(ThreadId::new).collect())
}

struct Env {
    mock: MockT3,
    pau: Node,
    max: Node,
    /// The guest side's T3 Code, paired.
    client: Client,
    /// Dev servers in `p-shared`'s root (T3 names `t-shared`) and `p-other`'s (`t-hidden`).
    shared: DevServer,
    hidden: DevServer,
    /// The mock's workspace, then Pau's and Max's node dirs.
    dirs: [TempDir; 3],
}

impl Env {
    async fn new(policy: SharePolicy) -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = dunce::canonicalize(root.path()).unwrap();
        std::fs::create_dir_all(workspace.join("shared/src")).unwrap();
        std::fs::create_dir_all(workspace.join("other")).unwrap();
        std::fs::write(workspace.join("shared/src/lib.rs"), "pub fn shared() {}").unwrap();
        std::fs::write(workspace.join("other/secret.txt"), "top secret").unwrap();
        let shared = DevServer::start(&workspace.join("shared"));
        let hidden = DevServer::start(&workspace.join("other"));
        let mock = MockT3::start(workspace, shared.port, hidden.port).await;

        let (pau, pau_dir) = real_node("Pau", &mock.origin()).await;
        // Max's own T3 Code is not running: his host side just keeps retrying.
        let (max, max_dir) = real_node("Max", "http://127.0.0.1:9").await;
        befriend(&pau, &max).await;
        pau.set_share_policy(&max.id(), policy).unwrap();
        let client = Client::pair(&max, &pau).await;
        let env = Self {
            mock,
            pau,
            max,
            client,
            shared,
            hidden,
            dirs: [root, pau_dir, max_dir],
        };
        env.until_mirrored().await;
        env
    }

    /// Pau's app quits and starts again.
    async fn restart_pau(self) -> Self {
        let Self {
            mock,
            pau,
            max,
            client,
            shared,
            hidden,
            dirs,
        } = self;
        let id = pau.id();
        pau.shutdown().await;
        drop(pau);
        eventually("offline after shutdown", || !online(&max, &id)).await;
        let pau = start_real(dirs[1].path(), &mock.origin()).await;
        introduce(&max, &pau);
        wait_online(&max, &pau).await;
        let env = Self {
            mock,
            pau,
            max,
            client,
            shared,
            hidden,
            dirs,
        };
        env.until_mirrored().await;
        env
    }

    fn path(&self, rel: &str) -> String {
        self.mock.state.root.join(rel).to_str().unwrap().to_owned()
    }

    /// Pau's T3 Code data dir (`NodeConfig::t3_home` in [`real_node`]).
    #[cfg(unix)]
    fn pau_t3_home(&self) -> std::path::PathBuf {
        self.dirs[1].path().join("t3")
    }

    fn set_share(&self, policy: SharePolicy) {
        self.pau.set_share_policy(&self.max.id(), policy).unwrap();
    }

    /// The chats Pau holds as Max's own in `project`.
    fn created_threads(&self, project: &str) -> BTreeSet<String> {
        self.pau.store().read(|state| {
            state.friends[&self.max.id()]
                .created_threads
                .get(project)
                .into_iter()
                .flatten()
                .map(|id| id.0.clone())
                .collect()
        })
    }

    async fn until_mirrored(&self) {
        until("the host serves the shell", || async {
            (self.client.get("/api/orchestration/shell").await.0 == 200).then_some(())
        })
        .await;
    }

    /// A raw `coop/t3/1` stream from Max's node to Pau's host, opened with `request`.
    async fn open(&self, request: T3Request) -> (SendStream, RecvStream) {
        let peer = self.max.peer(&self.pau.id()).unwrap();
        let (mut send, recv) = peer.open_t3().await.unwrap();
        write_frame(&mut send, &request).await.unwrap();
        (send, recv)
    }

    /// A raw `GET` from Max's node to Pau's host, marked as `marker`; the answer's head.
    async fn raw_get(
        &self,
        path: &str,
        marker: &str,
    ) -> (u16, BTreeMap<String, String>, RecvStream) {
        let request = T3Request::Http {
            method: "GET".into(),
            path_and_query: path.into(),
            headers: vec![("x-coop-auth".into(), marker.into())],
        };
        let (mut send, mut recv) = self.open(request).await;
        send.finish().unwrap();
        let T3Response::Http { status, headers } = read_frame(&mut recv).await.unwrap() else {
            panic!("not an HTTP answer");
        };
        (status, headers.into_iter().collect(), recv)
    }

    /// A raw `GET` from Max's node to Pau's host, marked as `marker`.
    async fn raw(&self, path: &str, marker: &str) -> (u16, BTreeMap<String, String>, String) {
        let (status, headers, mut recv) = self.raw_get(path, marker).await;
        let body = recv.read_to_end(1 << 24).await.unwrap();
        (status, headers, String::from_utf8(body).unwrap())
    }

    /// A raw socket from Max's node to Pau's host on `target`, marked as `marker`.
    async fn raw_socket(&self, target: &str, marker: &str) -> (T3Response, SendStream, RecvStream) {
        let request = T3Request::WsOpen {
            path_and_query: target.into(),
            headers: vec![("x-coop-auth".into(), marker.into())],
        };
        let (send, mut recv) = self.open(request).await;
        let answer = read_frame(&mut recv).await.unwrap();
        (answer, send, recv)
    }

    /// What Pau's host answers when Max asks to tunnel to `port`.
    async fn ask_tunnel(&self, port: u16) -> TunnelResponse {
        let peer = self.max.peer(&self.pau.id()).unwrap();
        let (mut send, mut recv) = peer.open_bi(Alpn::Tunnel).await.unwrap();
        write_frame(&mut send, &TunnelRequest { port })
            .await
            .unwrap();
        read_frame(&mut recv).await.unwrap()
    }

    fn advertised(&self) -> BTreeSet<u16> {
        self.advertised_threads().into_keys().collect()
    }

    /// The ports Max is offered, with the chat each names.
    fn advertised_threads(&self) -> BTreeMap<u16, Option<String>> {
        self.max
            .friend(&self.pau.id())
            .and_then(|friend| friend.remote)
            .map(|remote| {
                let ports = remote.ports.into_iter();
                ports.map(|p| (p.port, p.thread_id)).collect()
            })
            .unwrap_or_default()
    }

    /// Neither side of the proxy ever sees the other's credentials.
    fn assert_no_credentials_crossed(&self) {
        let received = self.client.received.lock().unwrap().join("\n");
        assert!(!received.contains(HOST_TOKEN), "the host's session leaked");
        assert!(!received.contains("host-session-id"));
        assert!(!received.contains("real-host-env"));
        let log = self.mock.state.log();
        assert!(
            !log.contains(&self.client.token),
            "the client token reached T3"
        );
        assert!(!log.contains("wsTicket") && !log.contains("x-coop-auth"));
    }
}

/// Max's T3 Code, as far as the tests need it; remembers everything it was told.
struct Client {
    port: u16,
    http: reqwest::Client,
    token: String,
    /// The environment it added, as the descriptor named it.
    environment_id: String,
    received: std::sync::Mutex<Vec<String>>,
}

impl Client {
    /// "Add to T3 Code", as T3 Code's onboarding does it: the descriptor first, without any
    /// credential (before the one-time code is spent), then the code for a token.
    async fn pair(max: &Node, pau: &Node) -> Self {
        let port = until("Pau's grants reach Max", || async {
            let friend = max.friend(&pau.id())?;
            let granted = friend
                .remote
                .is_some_and(|remote| !remote.scopes.is_empty());
            granted.then_some(friend.guest_port).flatten()
        })
        .await;
        let link = max.t3_pair_link(&pau.id()).unwrap();
        let code = link.rsplit("token%3D").next().unwrap().to_owned();
        let http = reqwest::Client::new();
        let descriptor = until("the descriptor answers", || async {
            descriptor(&http, port).await.ok()
        })
        .await;
        let answer: Value = http
            .post(format!("http://127.0.0.1:{port}/oauth/token"))
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", code.as_str()),
                (
                    "subject_token_type",
                    "urn:ietf:params:oauth:token-type:bootstrap_token",
                ),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // The legacy vocabulary in `scope`, the exact scopes in `permissions`.
        let scope = answer["scope"].as_str().unwrap();
        assert!(scope.contains("orchestration:read") && !scope.contains("filesystem:read"));
        assert!(
            answer["permissions"]
                .as_array()
                .unwrap()
                .contains(&json!("filesystem:read"))
        );
        Self {
            port,
            http,
            token: answer["access_token"].as_str().unwrap().to_owned(),
            environment_id: descriptor["environmentId"].as_str().unwrap().to_owned(),
            received: Default::default(),
        }
    }

    /// Renews its session by its access token, as T3 Code does; the answer.
    async fn renew(&self) -> Value {
        let renewed = self
            .http
            .post(self.url("/oauth/token"))
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", self.token.as_str()),
                (
                    "subject_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(renewed.status(), 200);
        renewed.json().await.unwrap()
    }

    /// The descriptor, fetched as T3 Code fetches it: without any credential.
    async fn descriptor(&self) -> Value {
        let descriptor = descriptor(&self.http, self.port).await.unwrap();
        self.remember(descriptor.to_string());
        descriptor
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn remember(&self, what: String) {
        self.received.lock().unwrap().push(what);
    }

    async fn get(&self, path: &str) -> (u16, String) {
        self.fetch(self.http.get(self.url(path)).bearer_auth(&self.token))
            .await
    }

    /// Without the client token, as a web page on Max's machine could.
    async fn get_bare(&self, path: &str) -> (u16, String) {
        self.fetch(self.http.get(self.url(path))).await
    }

    async fn fetch(&self, request: reqwest::RequestBuilder) -> (u16, String) {
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        self.remember(format!("{:?}", response.headers()));
        let body = response.text().await.unwrap();
        self.remember(body.clone());
        (status, body)
    }

    async fn socket(&self) -> Rpc<'_> {
        let ticket: Value = self
            .http
            .post(self.url("/api/auth/websocket-ticket/rpc"))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let url = format!(
            "ws://127.0.0.1:{}/ws?wsTicket={}&orchestrationProtocol=2&clientSurface=desktop",
            self.port,
            ticket["ticket"].as_str().unwrap()
        );
        let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        Rpc {
            client: self,
            socket,
            next_id: 0,
            inbox: Vec::new(),
        }
    }
}

/// `GET /.well-known/t3/environment` on the guest proxy at `port` without any credential; the
/// status if it is not 200.
async fn descriptor(http: &reqwest::Client, port: u16) -> Result<Value, u16> {
    let response = http
        .get(format!(
            "http://127.0.0.1:{port}/.well-known/t3/environment"
        ))
        .send()
        .await
        .unwrap();
    match response.status().as_u16() {
        200 => Ok(response.json().await.unwrap()),
        status => Err(status),
    }
}

/// One Effect RPC socket, as T3 Code's client speaks it.
struct Rpc<'a> {
    client: &'a Client,
    socket: Socket,
    next_id: u64,
    inbox: Vec<Value>,
}

impl Rpc<'_> {
    async fn request(&mut self, tag: &str, payload: Value) -> u64 {
        self.next_id += 1;
        let request = json!({"_tag": "Request", "id": self.next_id, "tag": tag, "payload": payload, "headers": []});
        self.send(request).await;
        self.next_id
    }

    async fn send(&mut self, message: Value) {
        self.socket
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
    }

    /// The next message for request `id` matching `tag` (`Chunk` or `Exit`).
    async fn next(&mut self, id: u64, tag: &str) -> Value {
        loop {
            if let Some(at) = self
                .inbox
                .iter()
                .position(|m| m["requestId"] == id && m["_tag"] == tag)
            {
                return self.inbox.remove(at);
            }
            match self.receive().await {
                Message::Text(text) => {
                    self.client.remember(text.to_string());
                    let messages = match serde_json::from_str(&text).unwrap() {
                        Value::Array(messages) => messages,
                        one => vec![one],
                    };
                    // As T3 Code's client: every chunk is acknowledged as it arrives.
                    for chunk in messages.iter().filter(|m| m["_tag"] == "Chunk") {
                        self.send(json!({"_tag": "Ack", "requestId": chunk["requestId"]}))
                            .await;
                    }
                    self.inbox.extend(messages);
                }
                other => panic!("waiting for {tag} of {id}, got {other:?}"),
            }
        }
    }

    async fn call(&mut self, tag: &str, payload: Value) -> Value {
        let id = self.request(tag, payload).await;
        self.next(id, "Exit").await["exit"].take()
    }

    /// The shell: its snapshot, after T3's enrichment of it (which must name no more).
    async fn subscribe_shell(&mut self) -> (u64, Value) {
        let id = self
            .request("orchestration.subscribeShell", json!({}))
            .await;
        let snapshot = self.next(id, "Chunk").await["values"][0]["snapshot"].take();
        let enrichment = self.next(id, "Chunk").await["values"][0].take();
        assert!(enrichment["resolvedRepositoryIdentityRoots"].is_array());
        let enriched = ids(&enrichment["snapshot"]["projects"]);
        assert!(
            enriched.is_subset(&ids(&snapshot["projects"])),
            "{enrichment}"
        );
        (id, snapshot)
    }

    /// The close code the socket ends with, skipping whatever was still in flight.
    async fn closed(&mut self) -> u16 {
        loop {
            match self.receive().await {
                Message::Close(Some(close)) => return close.code.into(),
                Message::Close(None) => panic!("closed without a code"),
                _ => {}
            }
        }
    }

    async fn receive(&mut self) -> Message {
        let next = tokio::time::timeout(WAIT, self.socket.next()).await;
        next.expect("a message in time").unwrap().unwrap()
    }
}

fn ids(list: &Value) -> BTreeSet<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn denied(exit: &Value) -> bool {
    exit["_tag"] == "Failure"
        && exit["cause"][0]["error"]["_tag"] == "EnvironmentAuthorizationError"
}

fn success(exit: &Value) -> bool {
    exit["_tag"] == "Success"
}

/// What T3 Code does, in order: "Add to T3 Code" (the descriptor without a credential, then
/// the pairing code), its session, a ticket and the socket; and on every reconnect the
/// descriptor again, without a credential.
#[tokio::test]
async fn t3_code_adds_and_reconnects_the_environment_as_it_does() {
    let env = Env::new(share(Preset::Reply, ChatScope::All)).await;
    let client = Client::pair(&env.max, &env.pau).await;

    let descriptor = client.descriptor().await;
    assert_eq!(descriptor["environmentId"], client.environment_id.as_str());
    assert_eq!(descriptor["label"], "Pau");
    assert_eq!(descriptor["orchestrationProtocolVersion"], 2);
    // Only what the proxy carries: no pull requests, server browser, peer links, or the shell
    // flags that would have the client fetch what the proxy refuses. Agents' tool calls it does.
    assert_eq!(
        descriptor["capabilities"],
        json!({"repositoryIdentity": true, "connectionProbe": true,
            "accessTokenRenewal": true, "attachmentUploads": true,
            "mcpModeLimitHeader": true, "linkFence": true})
    );

    let (status, session) = client.get("/api/auth/session").await;
    assert_eq!(status, 200);
    let session: Value = serde_json::from_str(&session).unwrap();
    assert_eq!(session["authenticated"], true);
    assert_eq!(
        session["permissions"],
        json!([
            "orchestration:read",
            "orchestration:operate",
            "filesystem:read"
        ])
    );

    let mut rpc = client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
    let config = rpc.call("server.getConfig", json!({})).await;
    assert_eq!(
        config["value"]["environment"]["environmentId"],
        client.environment_id.as_str()
    );

    // The socket drops (the host's T3 Code restarted); T3 Code checks the host, then reconnects.
    env.mock.stop().await;
    assert_eq!(rpc.closed().await, 1012);
    env.mock.restart().await;
    // Pairing again replaced the token `env.client` holds.
    until("the host serves the shell", || async {
        (client.get("/api/orchestration/shell").await.0 == 200).then_some(())
    })
    .await;
    assert_eq!(
        client.descriptor().await["environmentId"],
        client.environment_id.as_str()
    );
    let mut rpc = client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));

    // T3 asked for the descriptor without any credential every time.
    let asked = env.mock.state.authorizations("/.well-known/t3/environment");
    assert!(
        asked.len() >= 3 && asked.iter().all(Option::is_none),
        "{asked:?}"
    );
    env.assert_no_credentials_crossed();
}

#[tokio::test]
async fn friends_see_and_reach_only_what_is_shared() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let client = &env.client;

    // HTTP: the shell, threads, descriptor and session as the policy rewrites them.
    let (status, shell) = client.get("/api/orchestration/shell").await;
    assert_eq!(status, 200);
    let shell: Value = serde_json::from_str(&shell).unwrap();
    assert_eq!(ids(&shell["projects"]), set(&["p-shared"]));
    assert_eq!(
        ids(&shell["threads"]),
        set(&["t-shared", "t-sub", "t-second"])
    );
    assert!(shell.get("olderSettled").is_none());
    assert_eq!(
        client
            .get("/api/orchestration/threads/t-shared/bounded")
            .await
            .0,
        200
    );
    assert_eq!(
        client
            .get("/api/orchestration/threads/t-hidden/bounded")
            .await
            .0,
        404
    );
    let descriptor = client.descriptor().await;
    assert_eq!(descriptor["label"], "Pau");
    assert!(
        descriptor["environmentId"]
            .as_str()
            .unwrap()
            .starts_with("coop-")
    );
    let (_, session) = client.get("/api/auth/session").await;
    let session: Value = serde_json::from_str(&session).unwrap();
    assert_eq!(session["scopes"], json!(["orchestration:read"]));
    assert_eq!(
        session["permissions"],
        json!(["orchestration:read", "filesystem:read"])
    );
    assert_eq!(client.get("/api/projects").await.0, 403);

    // The socket: the same shell, and every rule on the way.
    let mut rpc = client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
    assert_eq!(
        ids(&snapshot["threads"]),
        set(&["t-shared", "t-sub", "t-second"])
    );

    let hidden = rpc
        .call(
            "orchestration.subscribeThread",
            json!({"threadId": "t-hidden"}),
        )
        .await;
    assert!(denied(&hidden), "{hidden}");
    let sub = rpc
        .request(
            "orchestration.subscribeThread",
            json!({"threadId": "t-sub"}),
        )
        .await;
    assert_eq!(
        rpc.next(sub, "Chunk").await["values"][0]["threadId"],
        "t-sub"
    );

    let visit = json!({"type": "thread.visit", "commandId": "c1", "threadId": "t-shared", "visitedAt": "now"});
    let visit = rpc.call("orchestration.dispatchCommand", visit).await;
    assert!(success(&visit), "{visit}");
    let message = json!({"type": "message.dispatch", "commandId": "c2", "createdBy": "user", "creationSource": "web",
        "threadId": "t-shared", "messageId": "m1", "text": "hi", "attachments": [], "dispatchMode": {"type": "start_immediately"}});
    let read_only = rpc.call("orchestration.dispatchCommand", message).await;
    assert!(denied(&read_only), "{read_only}");
    assert!(env.mock.state.commands().is_empty(), "nothing reached T3");

    let read = |cwd: &str, path: &str| json!({"cwd": env.path(cwd), "relativePath": path});
    let inside = rpc
        .call("projects.readFile", read("shared", "src/lib.rs"))
        .await;
    assert_eq!(inside["value"]["contents"], "pub fn shared() {}");
    for (cwd, path) in [("other", "secret.txt"), ("shared", "../other/secret.txt")] {
        let outside = rpc.call("projects.readFile", read(cwd, path)).await;
        assert!(denied(&outside), "{cwd} {path}: {outside}");
    }

    let config = rpc.call("server.getConfig", json!({})).await;
    assert!(config["value"].get("directEndpoints").is_none());
    assert_eq!(config["value"]["environment"]["label"], "Pau");

    // Signed asset URLs: only those minted for this friend, and never with the session.
    assert_eq!(client.get_bare(ASSET).await.0, 404);
    let resource = json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "src/lib.rs"}});
    let minted = rpc.call("assets.createUrl", resource).await;
    assert_eq!(minted["value"]["relativeUrl"], ASSET);
    assert_eq!(
        client.get_bare(ASSET).await,
        (200, "asset bytes".to_owned())
    );
    assert_eq!(client.get_bare("/api/assets/k1/forged").await.0, 404);
    assert_eq!(env.mock.state.authorizations("/api/assets/"), [None]);

    let host = format!("Bearer {HOST_TOKEN}");
    for authorization in env.mock.state.authorizations("/api/orchestration/") {
        assert_eq!(authorization.as_deref(), Some(host.as_str()));
    }
    env.assert_no_credentials_crossed();
}

/// A friend's new chat `id` in `p-shared`.
fn create(id: &str) -> Value {
    json!({"type": "thread.create", "commandId": format!("create-{id}"), "threadId": id,
        "projectId": "p-shared", "title": "New", "modelSelection": {}, "runtimeMode": "full-access",
        "interactionMode": "default", "branch": null, "worktreePath": null})
}

#[tokio::test]
async fn writes_follow_the_preset_and_new_chats_become_the_friends() {
    let env = Env::new(share(Preset::Reply, selected(&["t-shared"]))).await;
    let mut rpc = env.client.socket().await;

    let message = json!({"type": "message.dispatch", "commandId": "c1", "createdBy": "user", "creationSource": "web",
        "threadId": "t-shared", "messageId": "m1", "text": "hi", "attachments": [], "dispatchMode": {"type": "start_immediately"}});
    let replied = rpc.call("orchestration.dispatchCommand", message).await;
    assert!(success(&replied), "{replied}");
    let refused = rpc
        .call("orchestration.dispatchCommand", create("t-early"))
        .await;
    assert!(denied(&refused), "{refused}");
    assert_eq!(env.mock.state.commands(), ["message.dispatch"]);

    // Allowing new chats changes the grant: the socket resyncs.
    env.set_share(share(Preset::ReplyAndNewChats, selected(&["t-shared"])));
    assert_eq!(rpc.closed().await, 1012);

    let mut rpc = env.client.socket().await;
    let (shell, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["threads"]), set(&["t-shared", "t-sub"]));
    let created = rpc
        .call("orchestration.dispatchCommand", create("t-mine"))
        .await;
    assert!(success(&created), "{created}");
    assert_eq!(env.created_threads("p-shared"), set(&["t-mine"]));
    let mine = "/api/orchestration/threads/t-mine/bounded";
    assert_eq!(env.client.get(mine).await.0, 200, "usable right away");

    // It shows up live, and recording it did not cut the socket.
    let delta = rpc.next(shell, "Chunk").await;
    assert_eq!(delta["values"][0]["thread"]["id"], "t-mine");
    let probe = rpc.call("server.probe", json!({})).await;
    assert!(success(&probe), "{probe}");

    let mut fresh = env.client.socket().await;
    let (_, snapshot) = fresh.subscribe_shell().await;
    assert_eq!(
        ids(&snapshot["threads"]),
        set(&["t-shared", "t-sub", "t-mine"])
    );
    env.assert_no_credentials_crossed();
}

/// A chat the friend started that the host deletes is gone for them, also when it was moved out
/// of the share before, and after a restart: that it was theirs stays stored, but gives nothing.
#[tokio::test]
async fn deleting_a_chat_the_friend_started_revokes_it() {
    let env = Env::new(share(Preset::ReplyAndNewChats, selected(&["t-shared"]))).await;
    let bounded = |id: &str| format!("/api/orchestration/threads/{id}/bounded");
    let assert_gone = async |env: &Env| {
        let mut rpc = env.client.socket().await;
        for id in ["t-mine", "t-moved"] {
            assert_eq!(env.client.get(&bounded(id)).await.0, 404, "{id}");
            let read = json!({"threadId": id});
            let read = rpc.call("orchestration.getThreadProjection", read).await;
            assert!(denied(&read), "{read}");
            let replayed = rpc.call("orchestration.dispatchCommand", create(id)).await;
            assert!(denied(&replayed), "{replayed}");
        }
        assert_eq!(env.created_threads("p-shared"), set(&["t-mine", "t-moved"]));
    };
    let mut rpc = env.client.socket().await;
    for id in ["t-mine", "t-moved"] {
        let created = rpc.call("orchestration.dispatchCommand", create(id)).await;
        assert!(success(&created), "{created}");
        assert_eq!(env.client.get(&bounded(id)).await.0, 200, "{id}");
    }
    let listed = async |id: &str| {
        let projects = env.pau.projects().await.unwrap();
        let mut threads = projects.iter().flat_map(|p| &p.threads);
        threads.any(|thread| thread.id == id)
    };
    until("the mirror has both chats", || async {
        (listed("t-mine").await && listed("t-moved").await).then_some(())
    })
    .await;
    env.mock.state.move_thread("t-moved", "p-other");
    until("the moved chat is withdrawn", || async {
        (env.client.get(&bounded("t-moved")).await.0 == 404).then_some(())
    })
    .await;
    // Pau's mirror has forgotten a deleted chat once it is off Pau's own list of chats.
    for id in ["t-mine", "t-moved"] {
        env.mock.state.remove_thread(id);
        until("the mirror forgets the deleted chat", || async {
            (!listed(id).await).then_some(())
        })
        .await;
    }
    assert_gone(&env).await;
    drop(rpc);
    assert_gone(&env.restart_pau().await).await;
}

/// A mirror that does not get a new chat in time only holds its creation's answer back: the chat
/// is the friend's, and opens once the mirror has it.
#[tokio::test]
async fn a_creation_the_mirror_misses_is_still_answered() {
    let env = Env::new(share(Preset::ReplyAndNewChats, selected(&[]))).await;
    let mut rpc = env.client.socket().await;
    env.mock.state.hold_created();
    let created = rpc
        .call("orchestration.dispatchCommand", create("t-mine"))
        .await;
    assert!(success(&created), "{created}");
    assert_eq!(env.created_threads("p-shared"), set(&["t-mine"]));
    let mine = "/api/orchestration/threads/t-mine/bounded";
    assert_eq!(env.client.get(mine).await.0, 404);

    env.mock.state.publish_created();
    until("the chat opens", || async {
        (env.client.get(mine).await.0 == 200).then_some(())
    })
    .await;
    let probe = rpc.call("server.probe", json!({})).await;
    assert!(success(&probe), "the socket stayed open: {probe}");
}

/// The shell snapshot over HTTP, as T3 Code loads it first, asserting it is a snapshot.
async fn http_shell(client: &Client) -> Value {
    let (status, body) = client.get("/api/orchestration/shell").await;
    assert_eq!(status, 200, "{body}");
    let shell: Value = serde_json::from_str(&body).unwrap();
    assert!(shell["snapshotSequence"].is_u64(), "{shell}");
    shell
}

/// Nothing at all in a shell snapshot: what makes T3 Code drop its cache of the environment.
fn empty_shell(shell: &Value) -> bool {
    ["projects", "threads", "archivedThreads"]
        .iter()
        .all(|key| shell[*key].as_array().is_none_or(Vec::is_empty))
}

/// What a friend held off (paused, or hiding mine) still gets: a token renewed, and of the
/// host's server only what keeps their T3 Code connected; their activity reaches no one.
async fn assert_held_off(env: &Env, rpc: &mut Rpc<'_>) {
    let renewed = env.client.renew().await;
    assert_eq!(renewed["access_token"], env.client.token.as_str());
    let reported = env.mock.state.calls("server.reportClientActivity").len();
    let config = rpc.call("server.getConfig", json!({})).await;
    let providers = rpc.call("server.refreshProviders", json!({})).await;
    let activity = json!({"clientId": "c", "clientKind": "desktop-renderer", "visible": true,
        "focused": true, "recentlyInteracted": true, "scopes": [], "observedAt": "x"});
    let reports = rpc.call("server.reportClientActivity", activity).await;
    assert_eq!(reports["_tag"], "Success", "{reports}");
    assert_eq!(
        env.mock.state.calls("server.reportClientActivity").len(),
        reported,
        "absorbed"
    );
    let config = &config["value"];
    assert_eq!(
        config["environment"]["environmentId"],
        env.client.environment_id.as_str()
    );
    assert_eq!(providers["value"], json!({"providers": []}));
    let seen = format!("{config}{providers}");
    for host in [
        "/Users/host",
        "host-machine",
        "host-model",
        "9.9.9",
        "real-host-env",
    ] {
        assert!(!seen.contains(host), "{host}: {seen}");
    }
}

#[tokio::test]
async fn share_changes_resync_sockets_and_pause_serves_an_empty_environment() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    rpc.subscribe_shell().await;

    // Same scopes, more projects: only the host can tell the socket to resync.
    let mut wider = share(Preset::ReadOnly, ChatScope::All);
    wider
        .share
        .projects
        .insert("p-other".into(), ProjectShare::default());
    env.set_share(wider.clone());
    assert_eq!(rpc.closed().await, 1012);
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared", "p-other"]));
    assert!(ids(&snapshot["threads"]).contains("t-hidden"));

    // Paused: an environment with nothing in it, not an unreachable one, so Max's T3 Code
    // drops what it cached of Pau's.
    env.set_share(SharePolicy {
        paused: true,
        ..wider.clone()
    });
    assert_eq!(rpc.closed().await, 1012);
    assert!(empty_shell(&http_shell(&env.client).await));
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert!(empty_shell(&snapshot), "{snapshot}");
    for path in ["/api/auth/session", "/.well-known/t3/environment"] {
        assert_eq!(env.client.get(path).await.0, 200, "{path}");
    }
    assert_held_off(&env, &mut rpc).await;
    let read = rpc
        .call(
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"}),
        )
        .await;
    assert!(denied(&read), "nothing readable: {read}");
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));
    until("nothing offered but the base scopes", || async {
        let remote = env.max.friend(&env.pau.id())?.remote?;
        let base = remote.scopes.iter().all(|scope| scope.ends_with(":read"));
        (base && remote.ports.is_empty() && remote.projects.is_empty()).then_some(())
    })
    .await;

    // Unpaused: all of it again, on a socket the host resynced.
    env.set_share(wider);
    assert_eq!(rpc.closed().await, 1012);
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared", "p-other"]));
    assert_eq!(
        ids(&http_shell(&env.client).await["projects"]),
        set(&["p-shared", "p-other"])
    );
}

/// Max turns "Show in T3 Code" off for Pau: his T3 Code, asking as it does, gets an environment
/// with nothing in it (so it drops its cache), not an error; on again, all of it, at once.
#[tokio::test]
async fn hiding_empties_the_environment_and_showing_fills_it_again() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert!(!empty_shell(&snapshot));

    env.max.set_hidden(&env.pau.id(), true).unwrap();
    assert_eq!(rpc.closed().await, 1012);
    let shown = tokio::time::Instant::now();
    until("an empty environment, not an error", || async {
        let (status, body) = env.client.get("/api/orchestration/shell").await;
        let shell: Value = serde_json::from_str(&body).ok()?;
        (status == 200 && shell["snapshotSequence"].is_u64() && empty_shell(&shell)).then_some(())
    })
    .await;
    assert!(
        shown.elapsed() < Duration::from_secs(1),
        "{:?}",
        shown.elapsed()
    );
    // Asked to resume from its cursor, as T3 Code asks after a restart: a whole snapshot still.
    let (status, body) = env
        .client
        .get("/api/orchestration/shell?afterSequence=1&httpSnapshotFallback=true")
        .await;
    let shell: Value = serde_json::from_str(&body).unwrap();
    assert!(
        status == 200 && shell["snapshotSequence"].is_u64() && empty_shell(&shell),
        "{body}"
    );
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert!(empty_shell(&snapshot), "{snapshot}");
    assert_eq!(
        env.client.descriptor().await["environmentId"],
        env.client.environment_id
    );
    assert_held_off(&env, &mut rpc).await;
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));
    assert!(
        env.max
            .open_tunnel(&env.pau.id(), env.shared.port)
            .await
            .is_err()
    );

    env.max.set_hidden(&env.pau.id(), false).unwrap();
    let shown = tokio::time::Instant::now();
    assert_eq!(rpc.closed().await, 1012, "the host resyncs it");
    until("all of it again", || async {
        let (status, body) = env.client.get("/api/orchestration/shell").await;
        let shell: Value = serde_json::from_str(&body).ok()?;
        (status == 200 && ids(&shell["projects"]) == set(&["p-shared"])).then_some(())
    })
    .await;
    assert!(
        shown.elapsed() < Duration::from_secs(1),
        "{:?}",
        shown.elapsed()
    );
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
}

/// Max turns "Show in T3 Code" off while Pau is offline: Max's own guest proxy answers T3 Code
/// with an empty environment so it clears cached projects and chats without waiting on Pau.
#[tokio::test]
async fn hiding_empties_the_environment_while_the_friend_is_offline() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert!(!empty_shell(&snapshot));

    // Pau goes completely offline.
    let pau_id = env.pau.id();
    env.pau.shutdown().await;
    assert_eq!(rpc.closed().await, 1012);
    until("offline friend returns 503 while shown", || async {
        let (status, _) = env.client.get("/api/orchestration/shell").await;
        (status == 503).then_some(())
    })
    .await;

    // Max hides Pau while Pau is offline: the local proxy serves an empty environment at once.
    env.max.set_hidden(&pau_id, true).unwrap();
    let desc = env.client.descriptor().await;
    assert_eq!(desc["environmentId"], env.client.environment_id);
    let (status, body) = env.client.get("/api/auth/session").await;
    let session: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status, 200);
    assert_eq!(session["authenticated"], true);
    let (status, body) = env.client.get("/api/orchestration/shell").await;
    let shell: Value = serde_json::from_str(&body).unwrap();
    assert!(status == 200 && empty_shell(&shell), "{status}: {body}");
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert!(empty_shell(&snapshot), "{snapshot}");
    assert_held_off(&env, &mut rpc).await;
    let probe = rpc.call("server.probe", json!({})).await;
    assert!(success(&probe), "{probe}");
    let denied_cmd = rpc
        .call(
            "orchestration.dispatchCommand",
            json!({"type": "thread.delete", "commandId": "c1", "threadId": "t-shared"}),
        )
        .await;
    assert!(denied(&denied_cmd), "{denied_cmd}");

    // Turning "Show in T3 Code" back on drops the local hidden socket and falls back to offline.
    env.max.set_hidden(&pau_id, false).unwrap();
    assert_eq!(rpc.closed().await, 1012);
    let (status, _) = env.client.get("/api/orchestration/shell").await;
    assert_eq!(status, 503);
}

#[tokio::test]
async fn tunnels_reach_only_dev_servers_of_shared_chats() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    until("the shared dev server is advertised", || async {
        (env.advertised() == BTreeSet::from([env.shared.port])).then_some(())
    })
    .await;
    let local = env
        .max
        .open_tunnel(&env.pau.id(), env.shared.port)
        .await
        .unwrap();
    let mut socket = TcpStream::connect(("127.0.0.1", local)).await.unwrap();
    socket.write_all(b"ping").await.unwrap();
    let mut heard = [0; 4];
    socket.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");
    assert!(matches!(
        env.ask_tunnel(env.hidden.port).await,
        TunnelResponse::Denied { .. }
    ));

    // Only that chat shared: its dev server goes with the others.
    env.set_share(share(Preset::ReadOnly, selected(&["t-second"])));
    until("the dev server is withdrawn", || async {
        env.advertised().is_empty().then_some(())
    })
    .await;
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));
}

/// T3 rescans the host's ports only while one of its clients is in front of its user, and
/// the friend's T3 Code counts. The host's own scan offers a dev server their chat's agent
/// starts before that; T3's word then names the chat.
#[tokio::test]
async fn dev_servers_are_offered_before_t3_names_their_chat() {
    let env = Env::new(share(Preset::ReplyAndNewChats, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    let create = json!({"type": "thread.create", "commandId": "create-mine", "threadId": "t-mine",
        "projectId": "p-shared", "title": "New", "modelSelection": {}, "runtimeMode": "full-access",
        "interactionMode": "default", "branch": null, "worktreePath": null});
    let created = rpc.call("orchestration.dispatchCommand", create).await;
    assert!(success(&created), "{created}");

    let server = DevServer::start(&env.mock.state.root.join("shared"));
    env.mock.state.start_server(server.port, "t-mine");
    until("the dev server is offered", || async {
        (env.advertised_threads().get(&server.port) == Some(&None)).then_some(())
    })
    .await;
    let report = json!({"clientId": "friend-window", "clientKind": "desktop-renderer",
        "visible": true, "focused": true, "recentlyInteracted": true,
        "scopes": [{"type": "vcs-status", "cwd": env.path("other")}], "observedAt": "2026-01-01T00:00:00.000Z"});
    let reported = rpc.call("server.reportClientActivity", report).await;
    assert!(success(&reported), "{reported}");

    until("the friend's chat is named", || async {
        let thread = env.advertised_threads().remove(&server.port)?;
        (thread.as_deref() == Some("t-mine")).then_some(())
    })
    .await;
    assert!(matches!(
        env.ask_tunnel(server.port).await,
        TunnelResponse::Open
    ));
    // T3 heard that a client looks, not which of the host's paths it looks at.
    assert!(!env.mock.state.log().contains(&env.path("other")));
}

/// With only some chats shared, a dev server T3 ties to a chat the friend started is theirs:
/// offered, and on the host's sharing sheet to exclude.
#[tokio::test]
async fn dev_servers_of_chats_the_friend_started_reach_the_sharing_sheet() {
    let env = Env::new(share(Preset::ReplyAndNewChats, selected(&[]))).await;
    let mut rpc = env.client.socket().await;
    let create = json!({"type": "thread.create", "commandId": "create-mine", "threadId": "t-mine",
        "projectId": "p-shared", "title": "New", "modelSelection": {}, "runtimeMode": "full-access",
        "interactionMode": "default", "branch": null, "worktreePath": null});
    let created = rpc.call("orchestration.dispatchCommand", create).await;
    assert!(success(&created), "{created}");

    let server = DevServer::start(&env.mock.state.root.join("shared"));
    env.mock.state.start_server(server.port, "t-mine");
    env.mock.state.host_looks();
    until("the dev server is offered", || async {
        let thread = env.advertised_threads().remove(&server.port)?;
        (thread.as_deref() == Some("t-mine")).then_some(())
    })
    .await;
    let listed: Vec<_> = env
        .pau
        .friend(&env.max.id())
        .unwrap()
        .dev_servers
        .iter()
        .map(|s| (s.port.port, s.sharing))
        .collect();
    assert_eq!(
        listed,
        [(server.port, DevServerSharing::Shared)],
        "not the one of an unshared chat"
    );
}

/// A session's sheet lists a dev server only if some member is offered it: one in a worktree
/// of two members' chats, each seeing only their own, is no one's.
#[tokio::test]
async fn a_sessions_sheet_lists_no_dev_server_no_member_is_offered() {
    let env = Env::new(SharePolicy::default()).await;
    let ada = common::node("Ada").await;
    befriend(&env.pau, &ada).await;
    let jam = env
        .pau
        .create_session(
            "Jam",
            BTreeSet::new(),
            share(Preset::ReplyAndNewChats, selected(&[])).share,
            true,
        )
        .await
        .unwrap();
    common::join(&env.pau, &env.max, &jam).await;
    common::join(&env.pau, &ada, &jam).await;

    let worktree = env.mock.state.root.join("shared/wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut rpc = env.client.socket().await;
    for chat in ["t-max", "t-ada"] {
        let create = json!({"type": "thread.create", "commandId": chat, "threadId": chat,
            "projectId": "p-shared", "title": "New", "modelSelection": {}, "runtimeMode": "full-access",
            "interactionMode": "default", "branch": null, "worktreePath": env.path("shared/wt")});
        let created = rpc.call("orchestration.dispatchCommand", create).await;
        assert!(success(&created), "{created}");
    }
    let server = DevServer::start(&worktree);
    let listed = || {
        let session = env
            .pau
            .sessions()
            .into_iter()
            .find(|s| s.id == jam)
            .unwrap();
        let servers = session.dev_servers.iter();
        servers
            .map(|s| (s.port.port, s.sharing))
            .collect::<Vec<_>>()
    };
    until("Max's two chats offer it", || async {
        (listed() == [(server.port, DevServerSharing::Shared)]).then_some(())
    })
    .await;

    // Ada's the second: each member sees one chat of the worktree.
    env.pau
        .store()
        .update(|state| {
            for (member, chat) in [(env.max.id(), "t-max"), (ada.id(), "t-ada")] {
                let chats = BTreeSet::from([ThreadId::new(chat)]);
                let friend = state.friends.get_mut(&member).unwrap();
                friend.created_threads.insert("p-shared".to_owned(), chats);
            }
        })
        .unwrap();
    assert_eq!(listed(), [], "not offered to either");
}

/// As on a Windows host: T3 ties no agent's server to its chat and lists none to the host. The
/// host's scan finds it in the shared project all the same, and withdraws it with its process.
#[tokio::test]
async fn dev_servers_t3_does_not_list_are_offered_until_their_process_exits() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.mock.state.list_no_servers();
    let server = DevServer::start(&env.mock.state.root.join("shared/src"));
    until("the dev server is offered", || async {
        (env.advertised_threads() == BTreeMap::from([(env.shared.port, None), (server.port, None)]))
            .then_some(())
    })
    .await;
    let local = env
        .max
        .open_tunnel(&env.pau.id(), server.port)
        .await
        .unwrap();
    let mut socket = TcpStream::connect(("127.0.0.1", local)).await.unwrap();
    socket.write_all(b"ping").await.unwrap();
    let mut heard = [0; 4];
    socket.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");

    let port = server.port;
    drop(server);
    until("the dev server is withdrawn", || async {
        (!env.advertised().contains(&port)).then_some(())
    })
    .await;
    assert!(matches!(
        env.ask_tunnel(port).await,
        TunnelResponse::Denied { .. }
    ));
}

/// As on a macOS host: T3 ties whatever an agent's shell launched to its chat, here a tool
/// listening outside every project. Not the shared project's: neither offered nor reachable.
#[tokio::test]
async fn ports_t3_ties_to_a_shared_chat_that_run_elsewhere_are_not_offered() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let elsewhere = tempfile::tempdir().unwrap();
    let tool = DevServer::start(elsewhere.path());
    let server = DevServer::start(&env.mock.state.root.join("shared"));
    env.mock.state.start_server(tool.port, "t-shared");
    env.mock.state.start_server(server.port, "t-shared");
    env.mock.state.host_looks();
    // Both reach the host in one list.
    until("T3's list is mirrored", || async {
        let thread = env.advertised_threads().remove(&server.port)?;
        (thread.as_deref() == Some("t-shared")).then_some(())
    })
    .await;
    assert!(!env.advertised().contains(&tool.port));
    assert!(matches!(
        env.ask_tunnel(tool.port).await,
        TunnelResponse::Denied { .. }
    ));
}

/// With dev servers not shared, the scan's finds only reach the host's sharing sheet (as
/// withheld); paused, not even that.
#[tokio::test]
async fn dev_servers_stay_with_the_host_unless_shared() {
    let mut off = share(Preset::ReadOnly, ChatScope::All);
    off.share.share_dev_servers = false;
    let env = Env::new(off.clone()).await;
    let withheld = || -> BTreeSet<u16> {
        let friend = env.pau.friend(&env.max.id()).unwrap();
        friend
            .dev_servers
            .iter()
            .filter(|s| s.sharing == DevServerSharing::Withheld)
            .map(|s| s.port.port)
            .collect()
    };
    until("the host sees it withheld", || async {
        (withheld() == BTreeSet::from([env.shared.port])).then_some(())
    })
    .await;
    assert!(env.advertised().is_empty());
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));

    // Shared, but this one port excluded for them.
    let mut excluded = off.clone();
    excluded.share.share_dev_servers = true;
    excluded.share.excluded_ports = BTreeSet::from([env.shared.port]);
    env.set_share(excluded.clone());
    assert!(env.advertised().is_empty());
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));

    env.set_share(SharePolicy {
        paused: true,
        ..excluded
    });
    assert!(withheld().is_empty());
    assert!(env.advertised().is_empty());
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));
}

/// The read panels T3 Code loads with a thread answer as T3 would for someone who owns none of
/// what they show: no automations, provider statuses without the host's accounts.
#[tokio::test]
async fn thread_panels_load_without_errors_or_the_hosts_accounts() {
    let env = Env::new(share(Preset::Reply, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;

    let automations = rpc.request("scheduledTasks.subscribe", json!({})).await;
    assert_eq!(
        rpc.next(automations, "Chunk").await["values"],
        json!([{"tasks": []}])
    );
    let ended = rpc.next(automations, "Exit").await;
    assert!(success(&ended["exit"]), "{ended}");
    assert!(!env.mock.state.log().contains("scheduledTasks"));

    let providers = rpc.call("server.refreshProviders", json!({})).await;
    assert_eq!(
        providers["value"]["providers"][0]["auth"],
        json!({"status": "authenticated"})
    );
    let received = env.client.received.lock().unwrap().join("\n");
    assert!(!received.contains("host@example.com") && !received.contains("/Users/host"));
}

/// T3 Code gates its UI on the session's `permissions`: a share that is read-only everywhere
/// says so wherever T3 Code reads it. Presets differ per project, the session is environment
/// wide: one project that takes replies grants operate, and the read-only ones then refuse
/// writes with an error T3 Code shows as it is.
#[tokio::test]
async fn read_only_shares_read_as_read_only_and_mixed_ones_refuse_cleanly() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let read_only = json!(["orchestration:read", "filesystem:read"]);
    let session = || async {
        let (status, session) = env.client.get("/api/auth/session").await;
        assert_eq!(status, 200);
        serde_json::from_str::<Value>(&session).unwrap()
    };
    let session_now = session().await;
    assert_eq!(session_now["permissions"], read_only);
    assert_eq!(session_now["scopes"], json!(["orchestration:read"]));
    let renewed: Value = env
        .client
        .http
        .post(env.client.url("/oauth/token"))
        .form(&[
            ("subject_token", env.client.token.as_str()),
            (
                "subject_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renewed["permissions"], read_only);
    assert_eq!(renewed["scope"], "orchestration:read");

    let mut mixed = share(Preset::ReadOnly, ChatScope::All);
    mixed.share.projects.insert(
        "p-other".into(),
        ProjectShare {
            access: ProjectAccess {
                preset: Preset::Reply,
                ..ProjectAccess::default()
            },
            chats: ChatScope::All,
        },
    );
    env.set_share(mixed);
    until("the session grants operate", || async {
        let permissions = session().await["permissions"].clone();
        (permissions
            == json!([
                "orchestration:read",
                "orchestration:operate",
                "filesystem:read"
            ]))
        .then_some(())
    })
    .await;
    let mut rpc = env.client.socket().await;
    let reply = |thread: &str| {
        json!({"type": "message.dispatch", "commandId": format!("c-{thread}"), "createdBy": "user",
            "creationSource": "web", "threadId": thread, "messageId": format!("m-{thread}"), "text": "hi",
            "attachments": [], "dispatchMode": {"type": "start_immediately"}})
    };
    let refused = rpc
        .call("orchestration.dispatchCommand", reply("t-shared"))
        .await;
    assert!(denied(&refused), "{refused}");
    let error = &refused["cause"][0]["error"];
    assert_eq!(error["message"], "The host shared this read-only.");
    assert_eq!(error["requiredPermission"], "orchestration:operate");
    let replied = rpc
        .call("orchestration.dispatchCommand", reply("t-hidden"))
        .await;
    assert!(success(&replied), "{replied}");
    assert_eq!(env.mock.state.commands(), ["message.dispatch"]);
}

#[tokio::test]
async fn host_streams_carry_no_host_credentials() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    for path in [
        "/api/orchestration/shell",
        "/api/auth/session",
        "/.well-known/t3/environment",
        "/api/orchestration/threads/t-shared/bounded",
    ] {
        let (status, headers, body) = env.raw(path, "client").await;
        assert_eq!(status, 200, "{path}");
        assert!(!headers.contains_key("set-cookie") && !headers.contains_key("x-t3-session"));
        assert!(!body.contains(HOST_TOKEN), "{path}");
    }
    // Only the guest's own client earns the session; any other marker is refused here.
    let before = env.mock.state.authorizations("/api/").len();
    for marker in ["url-token", "none", "Client"] {
        for path in [
            "/api/orchestration/shell",
            "/api/orchestration/threads/t-shared/bounded",
        ] {
            assert_eq!(env.raw(path, marker).await.0, 401, "{marker} {path}");
        }
    }
    assert_eq!(env.mock.state.authorizations("/api/").len(), before);

    // T3's failures reach the friend as a status, without T3's detail.
    env.mock.state.break_thread("t-second");
    let (status, _, body) = env
        .raw("/api/orchestration/threads/t-second/bounded", "client")
        .await;
    assert_eq!((status, body.as_str()), (500, ""));
}

#[tokio::test]
async fn answers_503_while_t3_code_is_down_and_recovers() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    rpc.subscribe_shell().await;
    env.mock.stop().await;
    assert_eq!(rpc.closed().await, 1012);
    assert_eq!(env.client.get("/api/orchestration/shell").await.0, 503);
    until("the advertised dev server is withdrawn", || async {
        env.advertised().is_empty().then_some(())
    })
    .await;

    env.mock.restart().await;
    env.until_mirrored().await;
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
}

/// A revoked session is replaced through T3 Code's CLI, and requests go on; revoked again right
/// away, it is not replaced again so soon.
#[cfg(unix)]
#[tokio::test]
async fn renews_a_revoked_session_but_not_again_and_again() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let bin = env.pau_t3_home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let runs = env.pau_t3_home().join("runs");
    let script = format!(
        "#!/bin/sh\necho run >> \"{}\"\necho renewed-host-token\n",
        runs.display()
    );
    std::fs::write(bin.join("t3"), script).unwrap();
    std::fs::set_permissions(bin.join("t3"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli_runs = || {
        std::fs::read_to_string(&runs)
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    };

    env.mock.state.set_token("renewed-host-token");
    assert_eq!(env.client.get("/api/orchestration/shell").await.0, 200);
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
    let received = env.client.received.lock().unwrap().join("\n");
    assert!(!received.contains("renewed-host-token"));
    assert_eq!(cli_runs(), 1);

    // The owner revokes it again: friends are turned away instead of overruling them at once.
    env.mock.state.set_token("owner-only");
    for path in [
        "/api/orchestration/shell",
        "/api/orchestration/threads/t-shared/bounded",
        "/api/auth/session",
    ] {
        let (status, body) = env.client.get(path).await;
        assert!(matches!(status, 502 | 503), "{path}: {status}");
        assert!(!body.contains("host-trace-id") && !body.contains("authenticated"));
    }
    assert_eq!(cli_runs(), 1);
}

#[tokio::test]
async fn host_moving_or_deleting_a_thread_revokes_it_live() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let client = &env.client;
    let mut rpc = client.socket().await;
    let (shell, _) = rpc.subscribe_shell().await;
    let sub = rpc
        .request(
            "orchestration.subscribeThread",
            json!({"threadId": "t-second"}),
        )
        .await;
    rpc.next(sub, "Chunk").await;

    // Archived, it stays shared and moves for the friend too.
    env.mock.state.archive_thread("t-second");
    let moved = rpc.next(shell, "Chunk").await;
    assert_eq!(moved["values"][0]["location"], "archive", "{moved}");
    let bounded = "/api/orchestration/threads/t-second/bounded";
    assert_eq!(client.get(bounded).await.0, 200);

    // Moved into a project that is not shared: gone at once, open subscriptions included.
    env.mock.state.move_thread("t-shared", "p-other");
    let shared = "/api/orchestration/threads/t-shared/bounded";
    until("the moved thread is withdrawn", || async {
        (client.get(shared).await.0 == 404).then_some(())
    })
    .await;
    let watching = rpc
        .request(
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"}),
        )
        .await;
    assert!(denied(&rpc.next(watching, "Exit").await["exit"]));

    // Deleted while subscribed: the next event ends the subscription as not shared.
    let sub = rpc
        .request(
            "orchestration.subscribeThread",
            json!({"threadId": "t-sub"}),
        )
        .await;
    rpc.next(sub, "Chunk").await;
    env.mock.state.remove_thread("t-sub");
    until("the deleted thread is withdrawn", || async {
        let path = "/api/orchestration/threads/t-sub/bounded";
        (client.get(path).await.0 == 404).then_some(())
    })
    .await;
    env.mock
        .state
        .thread_event("t-sub", json!({"kind": "event", "text": "after"}));
    let ended = rpc.next(sub, "Exit").await;
    assert!(denied(&ended["exit"]), "{ended}");

    // A whole project removed: nothing of it is listed any more.
    env.mock.state.remove_project("p-shared");
    until("the removed project is withdrawn", || async {
        let (_, shell) = client.get("/api/orchestration/shell").await;
        let shell: Value = serde_json::from_str(&shell).ok()?;
        shell["projects"].as_array()?.is_empty().then_some(())
    })
    .await;
    assert!(!client.received.lock().unwrap().join("\n").contains("after"));
}

/// T3 stops a subscription after 8 unacknowledged chunks: the proxy passes the friend's acks
/// on, acks what it filters away, and the host's mirror acks its own.
#[tokio::test]
async fn acknowledgements_keep_subscriptions_flowing() {
    let env = Env::new(share(Preset::ReadOnly, selected(&["t-shared", "t-second"]))).await;
    let mut rpc = env.client.socket().await;
    let (shell, _) = rpc.subscribe_shell().await;
    let sub = rpc
        .request(
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"}),
        )
        .await;
    rpc.next(sub, "Chunk").await;
    for n in 0..20 {
        env.mock
            .state
            .thread_event("t-shared", json!({"kind": "event", "n": n}));
    }
    for n in 0..20 {
        assert_eq!(rpc.next(sub, "Chunk").await["values"][0]["n"], n);
    }

    // Twenty shell changes, all to a thread the friend does not see, then one they do.
    for n in 0..20 {
        let project = if n % 2 == 0 { "p-shared" } else { "p-other" };
        env.mock.state.move_thread("t-hidden", project);
    }
    env.mock.state.move_thread("t-second", "p-other");
    until("the mirror follows every change", || async {
        let path = "/api/orchestration/threads/t-second/bounded";
        (env.client.get(path).await.0 == 404).then_some(())
    })
    .await;
    let removed = rpc.next(shell, "Chunk").await;
    assert!(removed.to_string().contains("t-second"), "{removed}");
}

#[tokio::test]
async fn uploads_stream_to_their_signed_url_without_the_session() {
    let env = Env::new(share(Preset::Reply, ChatScope::All)).await;
    let client = &env.client;
    let upload = |body: Vec<u8>| async move {
        let response = client
            .http
            .post(client.url(UPLOAD))
            .body(body)
            .send()
            .await
            .unwrap();
        response.status().as_u16()
    };
    let big = vec![7u8; 3 << 20];
    assert_eq!(upload(big.clone()).await, 404, "not minted yet");

    let mut rpc = client.socket().await;
    let minted = rpc
        .call(
            "attachments.createUploadUrl",
            json!({"name": "a.png", "mimeType": "image/png", "sizeBytes": big.len()}),
        )
        .await;
    assert_eq!(minted["value"]["relativeUrl"], UPLOAD, "{minted}");
    // Larger than any body the proxy buffers: it streams.
    assert_eq!(upload(big).await, 204);
    let uploads = env.mock.state.uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].bytes, 3 << 20);
    assert_eq!(uploads[0].authorization, None);
}

#[tokio::test]
async fn minted_urls_follow_the_share() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let client = &env.client;
    let mut rpc = client.socket().await;
    let resource = json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "src/lib.rs"}});
    rpc.call("assets.createUrl", resource).await;

    // Served as a file server serves it: HEAD and ranges.
    let head = client.http.head(client.url(ASSET)).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], "11");
    let range = client
        .http
        .get(client.url(ASSET))
        .header("range", "bytes=1-4")
        .send()
        .await
        .unwrap();
    assert_eq!(range.status(), 206);
    assert_eq!(range.headers()["content-range"], "bytes 1-4/11");
    assert_eq!(range.text().await.unwrap(), "sset");

    // The share no longer covers what it reaches: dead.
    env.set_share(SharePolicy::default());
    until("the narrowed share refuses the URL", || async {
        (client.get_bare(ASSET).await.0 == 404).then_some(())
    })
    .await;
    // Paused: nothing is served, and what was minted is forgotten.
    env.set_share(SharePolicy {
        paused: true,
        ..share(Preset::ReadOnly, ChatScope::All)
    });
    until("the pause applies", || async {
        empty_shell(&http_shell(client).await).then_some(())
    })
    .await;
    assert_eq!(client.get_bare(ASSET).await.0, 404);
    // Unpaused, the friend mints anew: what was minted before the pause stays dead.
    env.set_share(share(Preset::ReadOnly, ChatScope::All));
    env.until_mirrored().await;
    assert_eq!(client.get_bare(ASSET).await.0, 404);
}

#[tokio::test]
async fn narrowing_or_pausing_cuts_answers_in_flight() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let read_on = |mut recv: RecvStream| async move {
        let mut read = 0;
        loop {
            let chunk = tokio::time::timeout(WAIT, recv.read_chunk(1 << 16))
                .await
                .expect("a chunk in time");
            match chunk {
                Ok(Some(chunk)) => read += chunk.len(),
                Ok(None) => panic!("finished as if complete"),
                Err(_) => return read,
            }
        }
    };
    let transcript = |thread: &str| format!("/api/orchestration/threads/{thread}/transcript");

    let (status, _, second) = env.raw_get(&transcript("t-second"), "client").await;
    assert_eq!(status, 200);
    let second = tokio::spawn(read_on(second));
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Narrowed past `t-second`, or narrowed at all: the answer is cut.
    let narrowed = share(Preset::ReadOnly, selected(&["t-shared"]));
    env.set_share(narrowed.clone());
    assert!(second.await.unwrap() > 0);

    let (_, _, shared) = env.raw_get(&transcript("t-shared"), "client").await;
    let shared = tokio::spawn(read_on(shared));
    // The friend's own new chat narrows nothing.
    env.pau
        .store()
        .update(|state| {
            let max = state.friends.get_mut(&env.max.id()).unwrap();
            max.created_threads
                .insert("p-shared".into(), [ThreadId::new("t-mine")].into());
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!shared.is_finished());

    env.set_share(SharePolicy {
        paused: true,
        ..narrowed
    });
    assert!(shared.await.unwrap() > 0);
}

#[tokio::test]
async fn stream_cap_and_header_timeout() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let peer = env.max.peer(&env.pau.id()).unwrap();
    // Streams that never finish saying what they want: one byte of a header each.
    let mut idle = Vec::new();
    for _ in 0..64 {
        let (mut send, recv) = peer.open_t3().await.unwrap();
        send.write_all(&[0]).await.unwrap();
        idle.push((send, recv));
    }
    until("the 65th stream is turned away", || async {
        let (status, _, body) = env.raw("/api/orchestration/shell", "client").await;
        (status == 429 && body.contains("too_many_requests")).then_some(())
    })
    .await;
    // Dropped once their header is overdue: their slots are free again.
    until("the idle streams time out", || async {
        (env.raw("/api/orchestration/shell", "client").await.0 == 200).then_some(())
    })
    .await;
}

#[tokio::test]
async fn sockets_refuse_what_no_client_sends() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let target = "/ws?orchestrationProtocol=2";

    // Only the guest's own client opens sockets.
    let (refused, ..) = env.raw_socket(target, "url-token").await;
    assert!(matches!(refused, T3Response::Http { status: 401, .. }));
    // A client without the orchestration protocol is told to update, as T3 tells it.
    let (outdated, ..) = env.raw_socket("/ws", "client").await;
    assert!(matches!(outdated, T3Response::Http { status: 426, .. }));

    let (accepted, mut send, mut recv) = env.raw_socket(target, "client").await;
    assert!(matches!(accepted, T3Response::WsAccepted { .. }));
    // Binary frames and pings are dropped; text goes on.
    write_ws_frame(&mut send, &WsFrame::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    write_ws_frame(&mut send, &WsFrame::Ping(vec![1].into()))
        .await
        .unwrap();
    let probe =
        json!({"_tag": "Request", "id": 1, "tag": "server.probe", "payload": {}, "headers": []});
    write_ws_frame(&mut send, &WsFrame::Text(probe.to_string()))
        .await
        .unwrap();
    let Some(WsFrame::Text(answer)) = read_ws_frame(&mut recv).await.unwrap() else {
        panic!("the probe's answer comes first");
    };
    assert!(answer.contains("Exit"), "{answer}");
    assert_eq!(env.mock.state.non_text_messages(), 0);

    // A request larger than the proxy judges is refused from its first bytes, unbuffered, and
    // the socket goes on.
    let too_large = 21 << 20;
    let request = format!(
        r#"{{"_tag":"Request","id":2,"tag":"assets.persistChatAttachments","payload":{{"x":"{}"}},"headers":[]}}"#,
        "x".repeat(too_large)
    );
    write_ws_frame(&mut send, &WsFrame::Text(request))
        .await
        .unwrap();
    let Some(WsFrame::Text(refused)) = read_ws_frame(&mut recv).await.unwrap() else {
        panic!("the refusal comes first");
    };
    let refused: Value = serde_json::from_str(&refused).unwrap();
    assert_eq!(refused["requestId"], 2);
    assert!(denied(&refused["exit"]), "{refused}");
    assert!(!env.mock.state.log().contains("persistChatAttachments"));
    let probe = probe.to_string().replace(r#""id":1"#, r#""id":3"#);
    write_ws_frame(&mut send, &WsFrame::Text(probe))
        .await
        .unwrap();
    let Some(WsFrame::Text(answer)) = read_ws_frame(&mut recv).await.unwrap() else {
        panic!("the socket goes on");
    };
    assert!(answer.contains(r#""requestId":3"#), "{answer}");

    // Larger than the proxy reads and no request: closed.
    let oversized = WsFrame::Text("x".repeat(too_large));
    tokio::spawn(async move { write_ws_frame(&mut send, &oversized).await });
    let close = tokio::time::timeout(WAIT, read_ws_frame(&mut recv))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&close, Some(WsFrame::Close(Some(close))) if close.code == 1009),
        "{close:?}"
    );
}

/// T3 reads ids as JavaScript numbers: one it would round closes the socket.
#[tokio::test]
async fn request_ids_above_2_53_close_the_socket() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    let probe = r#"{"_tag":"Request","id":9007199254740993,"tag":"server.probe","payload":{},"headers":[]}"#;
    rpc.socket.send(Message::text(probe)).await.unwrap();
    assert_eq!(rpc.closed().await, 1008);
    assert!(!env.mock.state.log().contains("server.probe"));
}

/// A friend who stops reading leaves the host stuck writing to them; pausing them still cuts
/// the socket off.
#[tokio::test]
async fn a_friend_who_stops_reading_is_still_cut_off() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let (accepted, mut send, mut recv) = env
        .raw_socket("/ws?orchestrationProtocol=2", "client")
        .await;
    assert!(matches!(accepted, T3Response::WsAccepted { .. }));
    let subscribe = json!({"_tag": "Request", "id": 1, "tag": "orchestration.subscribeThread",
        "payload": {"threadId": "t-shared"}, "headers": []});
    write_ws_frame(&mut send, &WsFrame::Text(subscribe.to_string()))
        .await
        .unwrap();
    until("T3 Code has the subscription", || async {
        env.mock
            .state
            .log()
            .contains("orchestration.subscribeThread")
            .then_some(())
    })
    .await;
    // Far more than the stream lets through unread: the host gets stuck writing to the friend,
    // stops reading from T3 Code, and T3 Code gets stuck in turn.
    let big = "x".repeat(6 << 20);
    let sent = env.mock.state.chunks_sent();
    for _ in 0..8 {
        env.mock
            .state
            .thread_event("t-shared", json!({"kind": "event", "text": big}));
    }
    let mut last = sent;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let now = env.mock.state.chunks_sent();
        if now > sent && now == last {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "never got stuck");
        last = now;
    }
    assert!(last < sent + 8, "T3 Code could not pile its output up here");

    env.set_share(SharePolicy {
        paused: true,
        ..share(Preset::ReadOnly, ChatScope::All)
    });
    let cut = tokio::time::timeout(WAIT, async {
        loop {
            match read_ws_frame(&mut recv).await {
                Ok(Some(WsFrame::Text(_))) => {}
                other => return other,
            }
        }
    })
    .await
    .expect("cut off in time");
    assert!(cut.is_err(), "reset mid-frame, not closed: {cut:?}");
}

/// T3 Code asks for the metadata of every file a session shows in one batch, the friend's own
/// files among them: only the shared ones reach the host, the answer comes back whole and in
/// order.
#[tokio::test]
async fn metadata_batches_with_outside_paths_answer_for_the_shared_ones() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let mut rpc = env.client.socket().await;
    let lib = env.path("shared/src/lib.rs");
    let paths = json!([
        env.path("other/secret.txt"),
        lib,
        "/Users/max/notes.md",
        env.path("shared/gone.rs")
    ]);
    let answer = rpc
        .call("filesystem.getMetadata", json!({"paths": paths}))
        .await;
    assert_eq!(
        answer["value"],
        json!({"entries": [null, {"kind": "file", "byteLength": 18}, null, null]}),
        "{answer}"
    );
    assert_eq!(
        env.mock.state.calls("filesystem.getMetadata"),
        [json!({"paths": [lib, env.path("shared/gone.rs")]})]
    );
    let outside = json!({"paths": ["/Users/max/notes.md", env.path("other/secret.txt")]});
    let answer = rpc.call("filesystem.getMetadata", outside).await;
    assert_eq!(answer["value"], json!({"entries": [null, null]}));
    assert_eq!(env.mock.state.calls("filesystem.getMetadata").len(), 1);
}

/// A rendered HTML page loads its styles and images from its own token; what lies outside the
/// share never reaches the host.
#[cfg(unix)]
#[tokio::test]
async fn html_pages_load_their_sub_resources_through_the_proxy() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    std::fs::create_dir_all(env.mock.state.root.join("shared/site/css")).unwrap();
    std::fs::write(env.mock.state.root.join("shared/site/index.html"), "<html>").unwrap();
    std::os::unix::fs::symlink(
        env.mock.state.root.join("other"),
        env.mock.state.root.join("shared/site/leak"),
    )
    .unwrap();
    let client = &env.client;
    let mut rpc = client.socket().await;
    assert_eq!(client.get_bare("/api/assets/page1/css/a.css").await.0, 404);
    let page = json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "site/index.html"}});
    let minted = rpc.call("assets.createUrl", page).await;
    assert_eq!(minted["value"]["relativeUrl"], mock::PAGE);
    assert_eq!(client.get_bare(mock::PAGE).await.0, 200);
    assert_eq!(
        client.get_bare("/api/assets/page1/css/a.css").await,
        (200, "page file css/a.css".to_owned())
    );
    for refused in [
        "/api/assets/page1/leak/secret.txt",
        "/api/assets/page1/../k1/sig1",
    ] {
        assert!(client.get_bare(refused).await.0 >= 400, "{refused}");
    }
    assert!(
        env.mock
            .state
            .authorizations("/api/assets/page1/leak")
            .is_empty()
    );
    // A file that is no page serves itself alone.
    let file = json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "src/lib.rs"}});
    rpc.call("assets.createUrl", file).await;
    assert_eq!(client.get_bare("/api/assets/k1/other.css").await.0, 404);
    env.assert_no_credentials_crossed();
}

/// Makes `dir` a repository's top, with a `.git` shaped as Git makes one.
fn repository(dir: impl AsRef<std::path::Path>) {
    let git = dir.as_ref().join(".git");
    for sub in ["objects", "refs"] {
        std::fs::create_dir_all(git.join(sub)).unwrap();
    }
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// A project inside a larger repository sees Git's answers cut to the share; one that is its own
/// repository sees them as T3 gives them.
#[tokio::test]
async fn git_status_of_a_project_inside_a_larger_repository_keeps_to_the_share() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    let root = env.mock.state.root.clone();
    repository(&root);
    let mut rpc = env.client.socket().await;
    let status = json!({"cwd": env.path("shared")});
    let paths = |answer: &Value| -> Vec<Value> {
        answer["value"]["workingTree"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].clone())
            .collect()
    };
    let cut = rpc.call("vcs.refreshStatus", status.clone()).await;
    assert_eq!(paths(&cut), [json!("shared/src/lib.rs")], "{cut}");
    assert_eq!(cut["value"]["workingTree"]["insertions"], 1);
    repository(root.join("shared"));
    let own = rpc.call("vcs.refreshStatus", status).await;
    assert_eq!(paths(&own).len(), 2, "{own}");
    assert_eq!(own["value"]["workingTree"]["insertions"], 2);
}

/// The capabilities a project grants beyond its chats, end to end.
mod capabilities {
    use super::*;

    const DISPATCH: &str = "orchestration.dispatchCommand";

    fn settle(thread: &str) -> Value {
        json!({"type": "thread.settle", "commandId": format!("settle-{thread}"), "threadId": thread})
    }

    fn commit(env: &Env, action: &str) -> Value {
        json!({"actionId": format!("act-{action}"), "cwd": env.path("shared"), "action": action,
            "commitMessage": "From Max"})
    }

    fn reply_with(access: ProjectAccess) -> SharePolicy {
        share_with(
            ProjectAccess {
                preset: Preset::Reply,
                ..access
            },
            ChatScope::All,
        )
    }

    async fn capabilities(env: &Env) -> Value {
        env.client.descriptor().await["capabilities"].take()
    }

    #[tokio::test]
    async fn organizing_settles_where_granted_and_changes_resync_with_new_flags() {
        let env = Env::new(share(Preset::Reply, ChatScope::All)).await;
        let flags = capabilities(&env).await;
        assert!(flags.get("threadSettlement").is_none(), "{flags}");
        let mut rpc = env.client.socket().await;
        let refused = rpc.call(DISPATCH, settle("t-shared")).await;
        assert!(denied(&refused), "{refused}");
        assert_eq!(
            refused["cause"][0]["error"]["requiredPermission"],
            "orchestration:operate"
        );
        assert!(env.mock.state.commands().is_empty());

        env.set_share(reply_with(ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..ProjectAccess::default()
        }));
        assert_eq!(rpc.closed().await, 1012);
        let flags = capabilities(&env).await;
        assert_eq!(flags["threadSettlement"], true, "{flags}");
        assert_eq!(flags["threadPinning"], true, "{flags}");
        assert!(flags.get("pullRequests").is_none(), "{flags}");

        let mut rpc = env.client.socket().await;
        let settled = rpc.call(DISPATCH, settle("t-shared")).await;
        assert!(success(&settled), "{settled}");
        let hidden = rpc.call(DISPATCH, settle("t-hidden")).await;
        assert!(denied(&hidden), "{hidden}");
        let delete = json!({"type": "thread.delete", "commandId": "d", "threadId": "t-shared"});
        let delete = rpc.call(DISPATCH, delete).await;
        assert!(denied(&delete), "{delete}");
        assert_eq!(env.mock.state.commands(), ["thread.settle"]);
        env.assert_no_credentials_crossed();
    }

    #[tokio::test]
    async fn files_are_written_in_the_shared_project_only() {
        let env = Env::new(reply_with(ProjectAccess {
            files: true,
            ..ProjectAccess::default()
        }))
        .await;
        std::fs::create_dir_all(env.path("shared/.git/hooks")).unwrap();
        let session: Value =
            serde_json::from_str(&env.client.get("/api/auth/session").await.1).unwrap();
        assert!(
            session["permissions"]
                .as_array()
                .unwrap()
                .contains(&json!("filesystem:write"))
        );

        let mut rpc = env.client.socket().await;
        let write = |cwd: &str, relative: &str| json!({"cwd": env.path(cwd), "relativePath": relative, "contents": "echo hi"});
        let written = rpc
            .call("projects.writeFile", write("shared", "src/new.rs"))
            .await;
        assert!(success(&written), "{written}");
        for (cwd, relative) in [
            ("shared", ".git/hooks/pre-commit"),
            ("shared", "t3.json"),
            ("other", "secret.txt"),
            ("shared", "../other/secret.txt"),
            ("shared/src", "../t3.json"),
        ] {
            let refused = rpc.call("projects.writeFile", write(cwd, relative)).await;
            assert!(denied(&refused), "{cwd} {relative}: {refused}");
        }
        let calls = env.mock.state.calls("projects.writeFile");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["relativePath"], "src/new.rs");
    }

    #[tokio::test]
    async fn git_local_commits_and_push_needs_its_own_level() {
        let local = ProjectAccess {
            git: GitAccess::Local,
            ..ProjectAccess::default()
        };
        let env = Env::new(reply_with(local)).await;
        repository(env.path("shared"));
        let mut rpc = env.client.socket().await;
        let committed = rpc
            .call("git.runStackedAction", commit(&env, "commit"))
            .await;
        assert!(success(&committed), "{committed}");
        let pushed = rpc
            .call("git.runStackedAction", commit(&env, "commit_push"))
            .await;
        assert!(denied(&pushed), "{pushed}");
        assert_eq!(
            pushed["cause"][0]["error"]["requiredPermission"],
            "source-control:write"
        );
        let pull = rpc
            .call("vcs.pull", json!({"cwd": env.path("shared")}))
            .await;
        assert!(denied(&pull), "{pull}");

        env.set_share(reply_with(ProjectAccess {
            git: GitAccess::LocalAndPush,
            ..local
        }));
        assert_eq!(rpc.closed().await, 1012);
        let mut rpc = env.client.socket().await;
        let pushed = rpc
            .call("git.runStackedAction", commit(&env, "commit_push"))
            .await;
        assert!(success(&pushed), "{pushed}");
        let actions: Vec<_> = env
            .mock
            .state
            .calls("git.runStackedAction")
            .iter()
            .map(|call| call["action"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(actions, ["commit", "commit_push"]);
    }

    #[tokio::test]
    async fn the_approval_cap_refuses_everything_that_bypasses_the_agent() {
        let mut policy = share_with(everything(), ChatScope::All);
        policy.share.require_approval = true;
        let env = Env::new(policy).await;
        repository(env.path("shared"));
        let session: Value =
            serde_json::from_str(&env.client.get("/api/auth/session").await.1).unwrap();
        let permissions = session["permissions"].as_array().unwrap();
        assert!(
            !permissions.contains(&json!("filesystem:write")),
            "{session}"
        );
        assert!(
            !permissions.contains(&json!("source-control:write")),
            "{session}"
        );

        let mut rpc = env.client.socket().await;
        let shared = env.path("shared");
        for (tag, payload) in [
            (
                "projects.writeFile",
                json!({"cwd": shared, "relativePath": "a.txt", "contents": "x"}),
            ),
            ("git.runStackedAction", commit(&env, "commit")),
            ("git.runStackedAction", commit(&env, "commit_push_pr")),
            ("vcs.createRef", json!({"cwd": shared, "refName": "x"})),
            ("vcs.pull", json!({"cwd": shared})),
            (
                DISPATCH,
                json!({"type": "thread.metadata.update", "commandId": "m", "threadId": "t-shared", "branch": "x"}),
            ),
        ] {
            let refused = rpc.call(tag, payload).await;
            assert!(denied(&refused), "{tag}: {refused}");
        }
        // Organizing goes through the host's own sidebar, not around the agent: it stays.
        let settled = rpc.call(DISPATCH, settle("t-shared")).await;
        assert!(success(&settled), "{settled}");
        assert!(env.mock.state.calls("projects.writeFile").is_empty());
        assert!(env.mock.state.calls("git.runStackedAction").is_empty());
        assert_eq!(env.mock.state.commands(), ["thread.settle"]);
    }
}
