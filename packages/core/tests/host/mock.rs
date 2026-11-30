//! A stand-in for the host's T3 Code server: the HTTP routes the proxy forwards, and a `/ws`
//! speaking enough Effect RPC for the proxy's mirror and a friend's client. It logs every
//! request it sees and plants its own credential in every answer.
//!
//! Where the proxy depends on it, it behaves as the real server does: `/api/auth/session`
//! answers `200 {authenticated: false}` for a session it does not accept (never 401); `/ws`
//! without the orchestration protocol is refused with 426 before any auth; the shell and
//! thread subscriptions stop after 8 chunks the client has not acknowledged (T3's
//! `OutputProtocol.ts`); the shell opens with the snapshot followed by an enrichment snapshot;
//! assets answer `HEAD` and ranges, and an HTML page's token serves the files beside it
//! (`PAGE`); `filesystem.getMetadata` answers `null` for what is not a file; `vcs.refreshStatus`
//! answers as for a repository at the workspace's root (`shared/src/lib.rs` and
//! `other/secret.txt` changed); uploads stream to a
//! URL-signed route; an interrupted
//! request ends with an `Exit` carrying the interruption; a chat's creation is answered before
//! the shell stream has it ([`PUBLISH_DELAY`]), unless [`Mock::hold_answers`]; local servers are rescanned only while
//! some client reports itself in front of its user (`server.reportClientActivity`), so a server
//! started meanwhile shows up once one does; `server.refreshProviders` answers with the host's
//! accounts.
//!
//! MCP as T3 0.1.13 serves it (checked against a real server): the OAuth endpoints a plain client
//! signs in at with a pairing code (the codes the fake CLI in the tests prints, `code-<n>`), and a
//! stateful `/mcp` (protocol 2025-06-18) that refuses any `Origin` (403), an unknown token (401)
//! and an unknown session (404), answers as JSON or one SSE event, and records every tool call.
//! Its tools answer from the world in T3's success shapes; `t3_thread_list` pages by 2 rows.
//!
//! World: `p-shared` (`<root>/shared`, with `src/lib.rs`) holds `t-shared`, its subagent
//! `t-sub`, and `t-second`; `p-other` (`<root>/other`, with `secret.txt`) holds `t-hidden`.
//! Discovered servers: `shared_port` (in `t-shared`'s terminal) and `hidden_port` (in
//! `t-hidden`'s).

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt, stream};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

pub const HOST_TOKEN: &str = "host-secret-token";
pub const ASSET: &str = "/api/assets/k1/sig1";
/// The URL T3 mints for an HTML page; `/api/assets/page1/<path>` serves its sub-resources.
pub const PAGE: &str = "/api/assets/page1/index.html";
const ASSET_BYTES: &[u8] = b"asset bytes";
pub const UPLOAD: &str = "/api/attachments/upload/up1";
/// Chunks a subscription may have unacknowledged before T3 stops sending (`OutputProtocol.ts`).
const MAX_PENDING_CHUNKS: usize = 8;
/// How much later than a chat's creation the shell stream has it: T3 batches its updates.
const PUBLISH_DELAY: Duration = Duration::from_millis(100);
/// Subscriptions T3 windows by chunk count.
const WINDOWED: &[&str] = &[
    "orchestration.subscribeShell",
    "orchestration.subscribeThread",
    "subscribeServerConfig",
];

pub struct MockT3 {
    pub state: Arc<Mock>,
    addr: SocketAddr,
    running: Mutex<Option<(watch::Sender<bool>, JoinHandle<()>)>>,
}

pub struct Mock {
    pub root: PathBuf,
    token: Mutex<String>,
    log: Mutex<Vec<Value>>,
    world: Arc<Mutex<World>>,
    events: broadcast::Sender<Push>,
    uploads: Mutex<Vec<Upload>>,
    /// Threads whose history fails to load.
    broken: Mutex<Vec<String>>,
    /// Shell updates of created chats, while they are held back.
    held: Mutex<Option<Vec<Value>>>,
    /// Whether commands and launches wait for their answer.
    unanswered: watch::Sender<bool>,
    /// Whether some client holds a foreground lease, which T3's port scan waits for.
    foreground: Mutex<bool>,
    mcp: Mutex<Mcp>,
}

/// T3's MCP sign-ins and sessions.
#[derive(Default)]
struct Mcp {
    /// Pairing codes spent, authorization codes by their PKCE challenge.
    spent: Vec<String>,
    authorizations: HashMap<String, String>,
    /// Tokens T3 accepts, and how many it issued.
    tokens: Vec<String>,
    issued: usize,
    sessions: Vec<String>,
    initialized: usize,
    /// Every `tools/call`: its headers, session and params.
    calls: Vec<Value>,
    sse: bool,
    /// How long `t3_thread_wait` holds a call, and `t3_thread_list` one for a later page.
    wait: Duration,
    page: Duration,
    /// Tool calls are answered with this status instead.
    failing: Option<StatusCode>,
    /// Tool calls are answered with another request's id.
    misnumbered: bool,
    /// Pairing-code decisions are refused.
    refusing: bool,
    running: usize,
    most_running: usize,
}

struct World {
    sequence: u64,
    projects: Vec<Value>,
    threads: Vec<Value>,
    archived: Vec<Value>,
    /// What the last scan found, as subscribers were told.
    servers: Value,
    /// Servers listening now; a scan finds them.
    listening: Vec<Value>,
}

/// What the server pushes to open subscriptions.
#[derive(Clone)]
enum Push {
    Shell(Value),
    Thread(String, Value),
    Servers(Value),
}

/// One upload as the route received it.
#[derive(Debug, Clone)]
pub struct Upload {
    pub bytes: usize,
    pub authorization: Option<String>,
}

impl MockT3 {
    pub async fn start(root: PathBuf, shared_port: u16, hidden_port: u16) -> Self {
        let p = |dir: &str| root.join(dir).to_str().unwrap().to_owned();
        let world = World {
            sequence: 10,
            projects: vec![
                project("p-shared", &p("shared")),
                project("p-other", &p("other")),
            ],
            threads: vec![
                thread("t-shared", "p-shared", None),
                thread("t-sub", "p-shared", Some("t-shared")),
                thread("t-second", "p-shared", None),
                thread("t-hidden", "p-other", None),
            ],
            archived: Vec::new(),
            servers: Value::Null,
            listening: vec![
                server(shared_port, "vite", "t-shared"),
                server(hidden_port, "secret-server", "t-hidden"),
            ],
        };
        let state = Arc::new(Mock {
            root,
            token: Mutex::new(HOST_TOKEN.to_owned()),
            log: Mutex::default(),
            world: Arc::new(Mutex::new(world)),
            events: broadcast::channel(256).0,
            uploads: Mutex::default(),
            broken: Mutex::default(),
            held: Mutex::default(),
            unanswered: watch::Sender::new(false),
            foreground: Mutex::default(),
            mcp: Mutex::new(Mcp {
                wait: Duration::from_millis(300),
                ..Mcp::default()
            }),
        });
        state.scan();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = Self {
            state,
            addr: listener.local_addr().unwrap(),
            running: Mutex::default(),
        };
        mock.serve(listener);
        mock
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stops answering, as when T3 Code quits: open sockets drop, the port refuses.
    pub async fn stop(&self) {
        let (stop, task) = self.running.lock().unwrap().take().unwrap();
        stop.send_replace(true);
        task.await.unwrap();
    }

    /// Answers again on the same port.
    pub async fn restart(&self) {
        let listener = TcpListener::bind(self.addr).await.unwrap();
        self.serve(listener);
    }

    fn serve(&self, listener: TcpListener) {
        let (stop, stopped) = watch::channel(false);
        let app = Router::new()
            .route("/.well-known/t3/environment", get(descriptor))
            .route("/api/auth/session", get(auth_session))
            .route("/api/orchestration/shell", get(shell))
            .route(
                "/api/orchestration/threads/{id}/bounded",
                get(thread_bounded),
            )
            .route(
                "/api/orchestration/threads/{id}/transcript",
                get(thread_transcript),
            )
            .route("/api/assets/{*rest}", get(asset))
            .route("/api/attachments/upload/{token}", post(upload))
            .route("/ws", get(ws))
            .route("/oauth/mcp/register", post(mcp_register))
            .route("/oauth/mcp/decision", post(mcp_decision))
            .route("/oauth/mcp/token", post(mcp_token))
            .route("/oauth/mcp/revoke", post(mcp_revoke))
            .route("/mcp", post(mcp))
            .layer(axum::middleware::from_fn_with_state(
                self.state.clone(),
                log,
            ))
            .with_state((self.state.clone(), stopped.clone()));
        let mut shutdown = stopped;
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown.wait_for(|stop| *stop).await;
                })
                .await
                .unwrap();
        });
        *self.running.lock().unwrap() = Some((stop, task));
    }
}

/// What the agents' tests, which need unix, ask of it.
#[cfg(unix)]
impl Mock {
    /// Commands and launches take effect, but are answered only once this ends; the shell
    /// stream has the chats they create at once.
    pub fn hold_answers(&self, hold: bool) {
        self.unanswered.send_replace(hold);
    }

    /// The tool calls `/mcp` received: `{headers, session, params}` each.
    pub fn mcp_calls(&self) -> Vec<Value> {
        self.mcp.lock().unwrap().calls.clone()
    }

    /// MCP tokens issued so far.
    pub fn mcp_tokens_issued(&self) -> usize {
        self.mcp.lock().unwrap().issued
    }

    /// Sessions opened so far (`initialize`).
    pub fn mcp_sessions_opened(&self) -> usize {
        self.mcp.lock().unwrap().initialized
    }

    /// The most tool calls that ran at once.
    pub fn mcp_most_running(&self) -> usize {
        self.mcp.lock().unwrap().most_running
    }

    /// Tool calls are answered `status` from now on.
    pub fn fail_mcp(&self, status: StatusCode) {
        self.mcp.lock().unwrap().failing = Some(status);
    }

    /// Tool calls are answered with another request's id from now on.
    pub fn misnumber_mcp(&self) {
        self.mcp.lock().unwrap().misnumbered = true;
    }

    /// Pairing-code decisions are refused from now on.
    pub fn refuse_mcp_decisions(&self) {
        self.mcp.lock().unwrap().refusing = true;
    }

    /// `t3_thread_list` holds a call for any page but the first this long from now on.
    pub fn hold_pages(&self, hold: Duration) {
        self.mcp.lock().unwrap().page = hold;
    }

    /// T3 takes `token` as an MCP client's, as one issued before.
    pub fn accept_mcp_token(&self, token: &str) {
        self.mcp.lock().unwrap().tokens.push(token.to_owned());
    }

    /// Whether T3 still takes `token`.
    pub fn takes_mcp_token(&self, token: &str) -> bool {
        self.mcp.lock().unwrap().tokens.iter().any(|t| t == token)
    }

    /// The user revokes every MCP client in T3 Code.
    pub fn revoke_mcp_tokens(&self) {
        self.mcp.lock().unwrap().tokens.clear();
    }

    /// T3 restarts: its MCP sessions, kept in memory, are gone.
    pub fn forget_mcp_sessions(&self) {
        self.mcp.lock().unwrap().sessions.clear();
    }

    /// Tool results come as an event stream from now on.
    pub fn answer_mcp_as_sse(&self) {
        self.mcp.lock().unwrap().sse = true;
    }

    /// `t3_thread_wait` holds a call this long from now on.
    pub fn hold_waits(&self, wait: Duration) {
        self.mcp.lock().unwrap().wait = wait;
    }
}

impl Mock {
    /// Everything T3 Code was asked, as JSON lines.
    pub fn log(&self) -> String {
        let log = self.log.lock().unwrap();
        log.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The commands `orchestration.dispatchCommand` carried, by type.
    pub fn commands(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|entry| entry["tag"] == "orchestration.dispatchCommand")
            .map(|entry| entry["payload"]["type"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The payloads of the RPCs tagged `tag` that reached it.
    pub fn calls(&self, tag: &str) -> Vec<Value> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|entry| entry["kind"] == "rpc" && entry["tag"] == tag)
            .map(|entry| entry["payload"].clone())
            .collect()
    }

    /// The `authorization` headers HTTP requests to `prefix` arrived with.
    pub fn authorizations(&self, prefix: &str) -> Vec<Option<String>> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|entry| {
                entry["kind"] == "http" && entry["path"].as_str().unwrap().starts_with(prefix)
            })
            .map(|entry| {
                entry["headers"]["authorization"]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }

    /// How many socket messages other than text frames arrived.
    pub fn non_text_messages(&self) -> usize {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|entry| entry["kind"] == "non-text")
            .count()
    }

    /// How many subscription chunks went out, on every socket.
    pub fn chunks_sent(&self) -> usize {
        let log = self.log.lock().unwrap();
        log.iter().filter(|entry| entry["kind"] == "chunk").count()
    }

    pub fn uploads(&self) -> Vec<Upload> {
        self.uploads.lock().unwrap().clone()
    }

    /// T3 Code accepts only `token` from now on (the user revoked the old session).
    #[cfg(unix)]
    pub fn set_token(&self, token: &str) {
        *self.token.lock().unwrap() = token.to_owned();
    }

    /// Loading the history of thread `id` fails from now on, with T3's own detail.
    pub fn break_thread(&self, id: &str) {
        self.broken.lock().unwrap().push(id.to_owned());
    }

    /// The shell stream lacks chats created from now on, until [`Mock::publish_created`].
    pub fn hold_created(&self) {
        *self.held.lock().unwrap() = Some(Vec::new());
    }

    pub fn publish_created(&self) {
        let held = self.held.lock().unwrap().take();
        held.into_iter()
            .flatten()
            .for_each(|item| self.push_shell(item));
    }

    async fn answers(&self) {
        let _ = self
            .unanswered
            .subscribe()
            .wait_for(|unanswered| !unanswered)
            .await;
    }

    /// The host deletes a thread.
    pub fn remove_thread(&self, id: &str) {
        let mut world = self.world.lock().unwrap();
        world.threads.retain(|t| t["id"] != id);
        let sequence = world.advance();
        self.push_shell(json!({"kind": "thread.removed", "sequence": sequence,
            "location": "active", "threadId": id}));
    }

    /// The host moves a thread into another project.
    pub fn move_thread(&self, id: &str, project: &str) {
        let mut world = self.world.lock().unwrap();
        let thread = world.threads.iter_mut().find(|t| t["id"] == id).unwrap();
        thread["projectId"] = json!(project);
        let thread = thread.clone();
        let sequence = world.advance();
        self.push_shell(json!({"kind": "thread.updated", "sequence": sequence,
            "location": "active", "thread": thread}));
    }

    /// The host archives a thread: it shows up in the archive before it leaves the active list.
    pub fn archive_thread(&self, id: &str) {
        let mut world = self.world.lock().unwrap();
        let at = world.threads.iter().position(|t| t["id"] == id).unwrap();
        let thread = world.threads.remove(at);
        world.archived.push(thread.clone());
        let updated = world.advance();
        let removed = world.advance();
        self.push_shell(json!({"kind": "thread.updated", "sequence": updated,
            "location": "archive", "thread": thread}));
        self.push_shell(json!({"kind": "thread.removed", "sequence": removed,
            "location": "active", "threadId": id}));
    }

    /// The host adds a project at `<root>/<dir>`, with one chat `thread`.
    pub fn add_project(&self, id: &str, dir: &str, thread_id: &str) {
        let root = self.root.join(dir).to_str().unwrap().to_owned();
        let (added, chat) = (project(id, &root), thread(thread_id, id, None));
        let mut world = self.world.lock().unwrap();
        world.projects.push(added.clone());
        world.threads.push(chat.clone());
        let project = world.advance();
        let thread = world.advance();
        self.push_shell(json!({"kind": "project.updated", "sequence": project, "project": added}));
        self.push_shell(json!({"kind": "thread.updated", "sequence": thread,
            "location": "active", "thread": chat}));
    }

    /// The host removes a project.
    pub fn remove_project(&self, id: &str) {
        let mut world = self.world.lock().unwrap();
        world.projects.retain(|p| p["id"] != id);
        let sequence = world.advance();
        self.push_shell(json!({"kind": "project.removed", "sequence": sequence, "projectId": id}));
    }

    /// An agent in thread `thread` starts a server on `port`, as T3 attributes one (by the
    /// agent's thread, with no terminal). Subscribers hear of it at the next scan.
    pub fn start_server(&self, port: u16, thread: &str) {
        let started = json!({"host": "localhost", "port": port, "url": format!("http://localhost:{port}"),
            "processName": "node", "pid": 2, "terminal": null, "agent": {"threadId": thread}});
        self.world.lock().unwrap().listening.push(started);
        if *self.foreground.lock().unwrap() {
            self.scan();
        }
    }

    /// The host's own T3 Code window comes to the front: T3 scans.
    pub fn host_looks(&self) {
        *self.foreground.lock().unwrap() = true;
        self.scan();
    }

    /// T3 on Windows, where an agent's servers are not listed to a subscriber naming no URLs.
    pub fn list_no_servers(&self) {
        self.world.lock().unwrap().listening.clear();
        self.scan();
    }

    /// T3's port scan, which runs while a client is in the foreground: subscribers hear of a
    /// changed list.
    fn scan(&self) {
        let mut world = self.world.lock().unwrap();
        let found = json!({"scannedAt": "now", "servers": world.listening});
        if world.servers["servers"] != found["servers"] {
            world.servers = found.clone();
            let _ = self.events.send(Push::Servers(found));
        }
    }

    /// A client's `server.reportClientActivity`: in front of its user, it keeps the scan going.
    fn report_activity(&self, report: &Value) {
        let foreground = report["visible"] == true
            && (report["focused"] == true || report["recentlyInteracted"] == true);
        *self.foreground.lock().unwrap() = foreground;
        if foreground {
            self.scan();
        }
    }

    /// Something happens in a thread: every subscription to it hears.
    pub fn thread_event(&self, id: &str, event: Value) {
        let _ = self.events.send(Push::Thread(id.to_owned(), event));
    }

    fn push_shell(&self, item: Value) {
        let _ = self.events.send(Push::Shell(item));
    }

    /// Adds a thread, which the shell stream has a little later, unless it changed by then: T3
    /// reads a thread as it sends it, never an older state after a newer one.
    fn create(&self, world: &mut World, sequence: u64, thread: Value) {
        world.threads.push(thread.clone());
        let item = json!({"kind": "thread.updated", "sequence": sequence, "location": "active",
            "thread": thread.clone()});
        if let Some(held) = &mut *self.held.lock().unwrap() {
            return held.push(item);
        }
        if *self.unanswered.borrow() {
            return self.push_shell(item);
        }
        let (world, events) = (self.world.clone(), self.events.clone());
        tokio::spawn(async move {
            tokio::time::sleep(PUBLISH_DELAY).await;
            if world.lock().unwrap().threads.contains(&thread) {
                let _ = events.send(Push::Shell(item));
            }
        });
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let expected = format!("Bearer {}", self.token.lock().unwrap());
        headers
            .get("authorization")
            .is_some_and(|value| value.as_bytes() == expected.as_bytes())
    }

    fn snapshot(&self) -> Value {
        let world = self.world.lock().unwrap();
        json!({"schemaVersion": 1, "snapshotSequence": world.sequence, "projects": world.projects,
            "threads": world.threads, "archivedThreads": world.archived,
            "olderSettled": {"counts": []}})
    }

    /// What `subscribeShell` opens with: the snapshot, then its enrichment of every project
    /// whose repository identity resolved (all of them here).
    fn initial_shell_items(&self) -> Vec<Value> {
        let snapshot = self.snapshot();
        let roots: Vec<Value> = snapshot["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["workspaceRoot"].clone())
            .collect();
        let mut enrichment = snapshot.clone();
        enrichment["threads"] = json!([]);
        enrichment["archivedThreads"] = json!([]);
        vec![
            json!({"kind": "snapshot", "snapshot": snapshot}),
            json!({"kind": "snapshot", "snapshot": enrichment,
                "resolvedRepositoryIdentityRoots": roots}),
        ]
    }

    fn record(&self, entry: Value) {
        self.log.lock().unwrap().push(entry);
    }
}

impl World {
    fn advance(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }
}

fn project(id: &str, root: &str) -> Value {
    json!({"id": id, "title": format!("Project {id}"), "workspaceRoot": root, "scripts": []})
}

fn thread(id: &str, project: &str, parent: Option<&str>) -> Value {
    json!({"id": id, "projectId": project, "title": format!("Chat {id}"), "runtimeMode": "full-access",
        "worktreePath": null, "branch": null, "status": "idle",
        "lineage": {"parentThreadId": parent, "relationshipToParent": parent.map(|_| "subagent"),
            "rootThreadId": parent.unwrap_or(id), "sideChat": false},
        "latestVisibleMessage": {"id": "m", "role": "user", "text": format!("secret of {id}")}})
}

fn server(port: u16, name: &str, thread: &str) -> Value {
    json!({"host": "127.0.0.1", "port": port, "url": format!("http://127.0.0.1:{port}"),
        "processName": name, "pid": 1, "terminal": {"threadId": thread, "terminalId": "term"}})
}

type Shared = State<(Arc<Mock>, watch::Receiver<bool>)>;

/// Logs every request, and plants the host's credential in every answer.
async fn log(
    State(mock): State<Arc<Mock>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let headers: serde_json::Map<String, Value> = request
        .headers()
        .iter()
        .map(|(name, value)| (name.to_string(), json!(value.to_str().unwrap_or_default())))
        .collect();
    mock.record(json!({"kind": "http", "method": request.method().as_str(),
        "path": request.uri().path(), "query": request.uri().query(), "headers": headers}));
    let mut response = next.run(request).await;
    let planted = format!("t3_session={}", mock.token.lock().unwrap());
    response
        .headers_mut()
        .insert("set-cookie", planted.parse().unwrap());
    response
        .headers_mut()
        .insert("x-t3-session", planted.parse().unwrap());
    response
}

/// What T3 answers a request without a valid session: its error, with detail the friend must
/// never see.
fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({"_tag": "EnvironmentAuthInvalidError", "traceId": "host-trace-id"})),
    )
        .into_response()
}

/// Public, as T3's is: answered whatever the request carries.
async fn descriptor() -> Response {
    axum::Json(
        json!({"environmentId": "real-host-env", "label": "host-machine",
        "platform": {"os": "darwin", "arch": "arm64"}, "serverVersion": "0.0.0-mock",
        "orchestrationProtocolVersion": 2,
        "capabilities": {"repositoryIdentity": true, "connectionProbe": true,
            "accessTokenRenewal": true, "attachmentUploads": true, "pullRequests": true,
            "serverBrowser": true, "peerLinks": true, "shellThreadFamilies": true,
            "threadSettlement": true, "threadPinning": true, "mcpModeLimitHeader": true,
            "linkFence": true}}),
    )
    .into_response()
}

/// As T3's `getSessionState`: a session it does not accept is `authenticated: false`, not 401.
async fn auth_session(State((mock, _)): Shared, headers: HeaderMap) -> Response {
    if !mock.authorized(&headers) {
        return axum::Json(json!({"authenticated": false, "auth": {"policy": "loopback-browser"}}))
            .into_response();
    }
    // The scopes this app asks for, and more the friend must never see.
    axum::Json(
        json!({"authenticated": true, "auth": {"policy": "loopback-browser"},
        "scopes": ["orchestration:read", "orchestration:operate", "terminal:operate", "access:write"],
        "permissions": ["orchestration:read", "orchestration:operate", "filesystem:read",
            "filesystem:write", "source-control:write", "terminal:read", "terminal:operate",
            "settings:write", "access:write"],
        "sessionId": "host-session-id"}),
    )
    .into_response()
}

async fn shell(State((mock, _)): Shared, headers: HeaderMap) -> Response {
    if !mock.authorized(&headers) {
        return unauthorized();
    }
    axum::Json(mock.snapshot()).into_response()
}

async fn thread_bounded(
    State((mock, _)): Shared,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !mock.authorized(&headers) {
        return unauthorized();
    }
    if mock.broken.lock().unwrap().contains(&id) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(
                json!({"message": format!("reading {id} failed at /Users/host/.t3"),
                "traceId": "host-trace-id"}),
            ),
        )
            .into_response();
    }
    axum::Json(json!({"threadId": id, "messages": [{"text": format!("history of {id}")}]}))
        .into_response()
}

/// A transcript that keeps coming, a line every 20 ms, until the reader goes away.
async fn thread_transcript(State((mock, _)): Shared, headers: HeaderMap) -> Response {
    if !mock.authorized(&headers) {
        return unauthorized();
    }
    let lines = stream::unfold(0u64, |n| async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Some((
            Ok::<_, Infallible>(Bytes::from(format!("line {n}\n"))),
            n + 1,
        ))
    });
    Response::new(Body::from_stream(lines))
}

/// Signed by its URL alone, as T3's are; `HEAD` and single ranges as a static file answers.
async fn asset(method: Method, Path(rest): Path<String>, headers: HeaderMap) -> Response {
    if let Some(file) = rest.strip_prefix("page1/") {
        return format!("page file {file}").into_response();
    }
    if format!("/api/assets/{rest}") != ASSET {
        return StatusCode::NOT_FOUND.into_response();
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'))
        .and_then(|(start, end)| Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()?)));
    let (status, bytes) = match range {
        Some((start, end)) if start <= end && end < ASSET_BYTES.len() => {
            (StatusCode::PARTIAL_CONTENT, &ASSET_BYTES[start..=end])
        }
        Some(_) => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
        None => (StatusCode::OK, ASSET_BYTES),
    };
    let mut response = (status, [(header::ACCEPT_RANGES, "bytes")]).into_response();
    if let Some((start, end)) = range {
        let range = format!("bytes {start}-{end}/{}", ASSET_BYTES.len());
        response
            .headers_mut()
            .insert(header::CONTENT_RANGE, range.parse().unwrap());
    }
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, bytes.len().into());
    if method != Method::HEAD {
        *response.body_mut() = Body::from(bytes);
    }
    response
}

/// Signed by its URL alone; streams the body in and answers 204, as T3's upload route does.
async fn upload(
    State((mock, _)): Shared,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if format!("/api/attachments/upload/{token}") != UPLOAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut bytes = 0;
    let mut body = body.into_data_stream();
    while let Some(chunk) = body.next().await {
        let Ok(chunk) = chunk else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        bytes += chunk.len();
    }
    let authorization = headers
        .get("authorization")
        .map(|value| value.to_str().unwrap().to_owned());
    mock.uploads.lock().unwrap().push(Upload {
        bytes,
        authorization,
    });
    StatusCode::NO_CONTENT.into_response()
}

async fn ws(
    State((mock, stopped)): Shared,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    // Checked before any credential, as T3 does.
    let protocol = query
        .unwrap_or_default()
        .split('&')
        .any(|pair| pair == "orchestrationProtocol=2");
    if !protocol {
        let incompatible = json!({"code": "orchestration_protocol_incompatible",
            "orchestrationProtocolVersion": 2});
        return (StatusCode::UPGRADE_REQUIRED, axum::Json(incompatible)).into_response();
    }
    if !mock.authorized(&headers) {
        return unauthorized();
    }
    upgrade.on_upgrade(move |socket| rpc(mock, socket, stopped))
}

/// One subscription's chunk window: what was sent unacknowledged, and what waits for room.
#[derive(Default)]
struct Subscription {
    thread: Option<String>,
    shell: bool,
    servers: bool,
    windowed: bool,
    unacked: usize,
    waiting: VecDeque<Value>,
}

/// Effect RPC, as much of it as the tests need.
async fn rpc(mock: Arc<Mock>, socket: WebSocket, mut stopped: watch::Receiver<bool>) {
    let (mut to_client, mut from_client) = socket.split();
    let mut events = mock.events.subscribe();
    let mut subscriptions: HashMap<String, Subscription> = HashMap::new();
    let mut held = Vec::new();
    loop {
        let mut chunks: Vec<(String, Value)> = Vec::new();
        let mut replies = Vec::new();
        tokio::select! {
            message = from_client.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    answer(&mock, &text, &mut subscriptions, &mut chunks, &mut replies, &mut held)
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => mock.record(json!({"kind": "non-text"})),
            },
            event = events.recv() => {
                let Ok(event) = event else { continue };
                for (id, subscription) in &subscriptions {
                    let value = match &event {
                        Push::Shell(item) if subscription.shell => item.clone(),
                        Push::Thread(thread, event) if subscription.thread.as_ref() == Some(thread) => {
                            event.clone()
                        }
                        Push::Servers(list) if subscription.servers => list.clone(),
                        _ => continue,
                    };
                    chunks.push((id.clone(), value));
                }
            },
            () = mock.answers(), if !held.is_empty() => replies.append(&mut held),
            // Gone without a word, as a quitting process is.
            () = async { let _ = stopped.wait_for(|stop| *stop).await; } => return,
        }
        for (id, value) in chunks {
            let subscription = subscriptions.get_mut(&id).unwrap();
            subscription.waiting.push_back(value);
        }
        for (id, subscription) in &mut subscriptions {
            while !subscription.waiting.is_empty()
                && !(subscription.windowed && subscription.unacked >= MAX_PENDING_CHUNKS)
            {
                let value = subscription.waiting.pop_front().unwrap();
                subscription.unacked += 1;
                let id: Value = serde_json::from_str(id).unwrap();
                replies.push(json!({"_tag": "Chunk", "requestId": id, "values": [value]}));
            }
        }
        for reply in replies {
            if to_client
                .send(Message::text(reply.to_string()))
                .await
                .is_err()
            {
                return;
            }
            if reply["_tag"] == "Chunk" {
                mock.record(json!({"kind": "chunk"}));
            }
        }
    }
}

/// Answers one frame from the client: replies go out at once, chunks through the window, and
/// `held` once answers do ([`Mock::hold_answers`]).
fn answer(
    mock: &Mock,
    text: &str,
    subscriptions: &mut HashMap<String, Subscription>,
    chunks: &mut Vec<(String, Value)>,
    replies: &mut Vec<Value>,
    held: &mut Vec<Value>,
) {
    let message: Value = serde_json::from_str(text).unwrap();
    let messages = match message {
        Value::Array(messages) => messages,
        one => vec![one],
    };
    for message in messages {
        let key = message["id"].to_string();
        match message["_tag"].as_str().unwrap() {
            "Request" => {
                let (id, tag, payload) = (
                    &message["id"],
                    message["tag"].as_str().unwrap(),
                    &message["payload"],
                );
                mock.record(
                    json!({"kind": "rpc", "tag": tag, "id": id, "payload": payload,
                    "headers": message["headers"]}),
                );
                let exit = |value: Value| json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Success", "value": value}});
                let mut subscribe = |subscription: Subscription, initial: Vec<Value>| {
                    let windowed = WINDOWED.contains(&tag);
                    subscriptions.insert(
                        key.clone(),
                        Subscription {
                            windowed,
                            ..subscription
                        },
                    );
                    chunks.extend(initial.into_iter().map(|value| (key.clone(), value)));
                };
                match tag {
                    "orchestration.subscribeShell" => {
                        let shell = Subscription {
                            shell: true,
                            ..Subscription::default()
                        };
                        subscribe(shell, mock.initial_shell_items());
                    }
                    "subscribeDiscoveredLocalServers" => {
                        let servers = mock.world.lock().unwrap().servers.clone();
                        let subscription = Subscription {
                            servers: true,
                            ..Subscription::default()
                        };
                        subscribe(subscription, vec![servers]);
                    }
                    "server.reportClientActivity" => {
                        mock.report_activity(payload);
                        replies.push(exit(Value::Null));
                    }
                    "server.refreshProviders" => replies.push(exit(json!({"providers": [{
                        "instanceId": "codex", "driver": "codex", "status": "ready",
                        "auth": {"status": "authenticated", "email": "host@example.com", "workspaceId": "host-workspace"},
                        "runtimePaths": {"homePath": "/Users/host/.codex"}}]}))),
                    "orchestration.subscribeThread" => {
                        let thread = payload["threadId"].as_str().unwrap().to_owned();
                        let opened = json!({"kind": "event", "threadId": thread});
                        let subscription = Subscription {
                            thread: Some(thread),
                            ..Subscription::default()
                        };
                        subscribe(subscription, vec![opened]);
                    }
                    "server.getConfig" => replies.push(exit(json!({
                        "environment": {"environmentId": "real-host-env", "label": "host-machine"},
                        "directEndpoints": [{"kind": "lan", "httpBaseUrl": "http://192.168.1.2:3773"}],
                        "cwd": "/Users/host/work", "hostname": "host-machine.local",
                        "keybindingsConfigPath": "/Users/host/.t3/keybindings.json",
                        "providers": [{"instanceId": "codex", "version": "9.9.9", "status": "ready",
                            "models": [{"slug": "host-model"}]}],
                        "settings": {"defaultModelSelection": {"model": "host-model"}},
                        "observability": {"logsDirectoryPath": "/Users/host/.t3/logs"}}))),
                    "orchestration.dispatchCommand" => {
                        let answers = if *mock.unanswered.borrow() { &mut *held } else { &mut *replies };
                        answers.push(exit(dispatch(mock, payload)))
                    }
                    "projects.readFile" => {
                        let path = PathBuf::from(payload["cwd"].as_str().unwrap())
                            .join(payload["relativePath"].as_str().unwrap());
                        replies.push(exit(json!({"contents": std::fs::read_to_string(path).unwrap()})))
                    }
                    "assets.createUrl" => {
                        let page = payload["resource"]["path"].as_str().is_some_and(|p| p.ends_with(".html"));
                        let url = if page { PAGE } else { ASSET };
                        replies.push(exit(json!({"relativeUrl": url, "expiresAt": u64::MAX / 2})))
                    }
                    "orchestration.getArchivedShellSnapshot" => {
                        let world = mock.world.lock().unwrap();
                        replies.push(exit(json!({"schemaVersion": 1, "snapshotSequence": world.sequence,
                            "projects": world.projects, "threads": world.archived})))
                    }
                    "orchestration.getThreadTitles" => {
                        let world = mock.world.lock().unwrap();
                        let asked = payload["threadIds"].as_array().unwrap();
                        let titles: serde_json::Map<String, Value> = world.threads.iter()
                            .chain(&world.archived)
                            .filter(|thread| asked.contains(&thread["id"]))
                            .map(|thread| (thread["id"].as_str().unwrap().to_owned(), thread["title"].clone()))
                            .collect();
                        replies.push(exit(Value::Object(titles)))
                    }
                    "vcs.refreshStatus" => {
                        let file = |path: &str| json!({"path": path, "insertions": 1, "deletions": 1});
                        replies.push(exit(json!({"isRepo": true, "hasPrimaryRemote": false, "isDefaultRef": true,
                            "refName": "main", "hasWorkingTreeChanges": true, "hasUpstream": false,
                            "aheadCount": 0, "behindCount": 0, "pr": null,
                            "workingTree": {"insertions": 2, "deletions": 2,
                                "files": [file("shared/src/lib.rs"), file("other/secret.txt")]}})))
                    }
                    "filesystem.getMetadata" => {
                        let entries: Vec<Value> = payload["paths"].as_array().unwrap().iter()
                            .map(|path| match std::fs::metadata(path.as_str().unwrap()) {
                                Ok(meta) if meta.is_file() => json!({"kind": "file", "byteLength": meta.len()}),
                                _ => Value::Null,
                            })
                            .collect();
                        replies.push(exit(json!({"entries": entries})))
                    }
                    "attachments.createUploadUrl" => replies.push(exit(json!({"attachmentId": "up1",
                        "relativeUrl": UPLOAD, "expiresAt": u64::MAX / 2}))),
                    _ => replies.push(exit(Value::Null)),
                }
            }
            "Ack" => {
                let key = message["requestId"].to_string();
                if let Some(subscription) = subscriptions.get_mut(&key) {
                    subscription.unacked = subscription.unacked.saturating_sub(1);
                }
            }
            // As T3's server: the interrupted request ends with an `Exit` saying so.
            "Interrupt" => {
                subscriptions.remove(&message["requestId"].to_string());
                replies.push(json!({"_tag": "Exit", "requestId": message["requestId"],
                    "exit": {"_tag": "Failure", "cause": [{"_tag": "Interrupt", "fiberId": 1}]}}));
            }
            "Ping" => replies.push(json!({"_tag": "Pong"})),
            _ => {}
        }
    }
}

fn dispatch(mock: &Mock, command: &Value) -> Value {
    let mut world = mock.world.lock().unwrap();
    let sequence = world.advance();
    if command["type"] == "thread.create" {
        let mut created = thread(
            command["threadId"].as_str().unwrap(),
            command["projectId"].as_str().unwrap(),
            None,
        );
        created["worktreePath"] = command["worktreePath"].clone();
        mock.create(&mut world, sequence, created);
    } else if command["type"] == "thread.fork" {
        let mut source = world.threads.iter();
        let source = source.find(|t| t["id"] == command["sourceThreadId"]);
        let project = source.unwrap()["projectId"].as_str().unwrap().to_owned();
        let fork = thread(command["targetThreadId"].as_str().unwrap(), &project, None);
        mock.create(&mut world, sequence, fork);
    }
    json!({"sequence": sequence})
}

/// The client id T3 derives from what a client registers; the mock knows one name.
const MCP_CLIENT_ID: &str = "client-coop-agents";

fn oauth_error(status: StatusCode, error: &str) -> Response {
    (
        status,
        axum::Json(json!({"error": error, "error_description": error})),
    )
        .into_response()
}

async fn mcp_register(axum::Json(registration): axum::Json<Value>) -> Response {
    if registration["client_name"] != "Co-op for T3 Code (agents)"
        || registration.get("software_id").is_some()
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    let answer = json!({"client_id": MCP_CLIENT_ID, "client_name": registration["client_name"],
        "redirect_uris": registration["redirect_uris"], "grant_types": ["authorization_code"],
        "response_types": ["code"], "token_endpoint_auth_method": "none"});
    (StatusCode::CREATED, axum::Json(answer)).into_response()
}

/// A pairing-code decision for `full-access`, as T3 takes it: a code the CLI printed, once.
async fn mcp_decision(
    State((mock, _)): Shared,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let (authorization, decision) = (&body["authorization"], &body["decision"]);
    let origin = format!("http://{}", headers["host"].to_str().unwrap());
    let code = decision["code"].as_str().unwrap_or_default().to_owned();
    let mut mcp = mock.mcp.lock().unwrap();
    let valid = !mcp.refusing
        && authorization["client_id"] == MCP_CLIENT_ID
        && authorization["code_challenge_method"] == "S256"
        && authorization["resource"] == format!("{origin}/mcp")
        && decision["_tag"] == "pairing-code"
        && decision["access"] == "full-access"
        && code.starts_with("code-")
        && !mcp.spent.contains(&code);
    if !valid {
        let refused = json!({"_tag": "AuthMcpApprovalError",
            "message": "That pairing code is unknown, expired, or already used."});
        return (StatusCode::BAD_REQUEST, axum::Json(refused)).into_response();
    }
    mcp.spent.push(code.clone());
    let granted = format!("auth-{code}");
    let challenge = authorization["code_challenge"].as_str().unwrap().to_owned();
    mcp.authorizations.insert(granted.clone(), challenge);
    let mut redirect = url::Url::parse(authorization["redirect_uri"].as_str().unwrap()).unwrap();
    redirect
        .query_pairs_mut()
        .append_pair("code", &granted)
        .append_pair("state", authorization["state"].as_str().unwrap())
        .append_pair("iss", &origin);
    axum::Json(json!({"redirectTo": redirect.as_str()})).into_response()
}

async fn mcp_token(
    State((mock, _)): Shared,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Response {
    use base64::Engine;
    use sha2::Digest;
    let mut mcp = mock.mcp.lock().unwrap();
    let Some(challenge) = mcp.authorizations.remove(&form["code"]) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
    };
    let verified = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(&form["code_verifier"]));
    if verified != challenge
        || form["client_id"] != MCP_CLIENT_ID
        || form["grant_type"] != "authorization_code"
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
    }
    mcp.issued += 1;
    let token = format!("mcp-token-{}", mcp.issued);
    mcp.tokens.push(token.clone());
    axum::Json(
        json!({"access_token": token, "token_type": "Bearer", "expires_in": 2_592_000,
        "scope": "orchestration:read orchestration:operate settings:write source-control:write"}),
    )
    .into_response()
}

async fn mcp_revoke(
    State((mock, _)): Shared,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Response {
    mock.mcp
        .lock()
        .unwrap()
        .tokens
        .retain(|t| *t != form["token"]);
    StatusCode::OK.into_response()
}

/// `POST /mcp` as T3's server checks and answers it.
async fn mcp(State((mock, _)): Shared, headers: HeaderMap, body: Bytes) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !mock.mcp.lock().unwrap().tokens.iter().any(|t| t == token) {
        let refused = json!({"error": "invalid_mcp_credential",
            "message": "A valid T3 Code MCP credential is required."});
        return (StatusCode::UNAUTHORIZED, axum::Json(refused)).into_response();
    }
    let accept = headers
        .get(header::ACCEPT)
        .map(|v| v.to_str().unwrap())
        .unwrap_or_default();
    if !(accept.contains("application/json") && accept.contains("text/event-stream")) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    if headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|v| v != "application/json")
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let message: Value = serde_json::from_slice(&body).unwrap();
    let session = headers
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_owned());
    if message["method"] == "initialize" {
        let mut mcp = mock.mcp.lock().unwrap();
        mcp.initialized += 1;
        let id = format!("session-{}", mcp.initialized);
        mcp.sessions.push(id.clone());
        let result = json!({"jsonrpc": "2.0", "id": message["id"], "result": {
            "protocolVersion": "2025-06-18", "capabilities": {"tools": {"listChanged": true}},
            "serverInfo": {"name": "T3 Code", "version": "0.0.0-mock"}}});
        return (
            [
                ("mcp-session-id", id),
                ("mcp-protocol-version", "2025-06-18".into()),
            ],
            axum::Json(result),
        )
            .into_response();
    }
    let known = session
        .as_ref()
        .is_some_and(|s| mock.mcp.lock().unwrap().sessions.contains(s));
    if !known {
        return StatusCode::NOT_FOUND.into_response();
    }
    if message["method"] != "tools/call" {
        return StatusCode::ACCEPTED.into_response();
    }
    let logged: serde_json::Map<String, Value> = headers
        .iter()
        .map(|(name, value)| (name.to_string(), json!(value.to_str().unwrap_or_default())))
        .collect();
    let (wait, page, sse, misnumbered) = {
        let mut mcp = mock.mcp.lock().unwrap();
        mcp.calls
            .push(json!({"headers": logged, "session": session, "params": message["params"]}));
        if let Some(status) = mcp.failing {
            return status.into_response();
        }
        mcp.running += 1;
        mcp.most_running = mcp.most_running.max(mcp.running);
        (mcp.wait, mcp.page, mcp.sse, mcp.misnumbered)
    };
    let (name, arguments) = (
        message["params"]["name"].as_str().unwrap(),
        &message["params"]["arguments"],
    );
    if name == "t3_thread_wait" {
        tokio::time::sleep(wait).await;
    }
    if name == "t3_thread_list" && arguments.get("cursor").is_some() {
        tokio::time::sleep(page).await;
    }
    let reply = mock.tool(name, arguments);
    if name == "t3_thread_launch" {
        mock.answers().await;
    }
    let id = if misnumbered {
        json!(-1)
    } else {
        message["id"].clone()
    };
    let reply = match reply {
        Ok(value) => json!({"jsonrpc": "2.0", "id": id, "result": {
            "content": [{"type": "text", "text": value.to_string()}], "structuredContent": value,
            "isError": false}}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    mock.mcp.lock().unwrap().running -= 1;
    if !sse {
        return axum::Json(reply).into_response();
    }
    let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress",
        "params": {"progressToken": 1, "progress": 1}});
    let events = format!("event: message\ndata: {progress}\n\nevent: message\ndata: {reply}\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], events).into_response()
}

impl Mock {
    /// A tool's success value, or a JSON-RPC error.
    fn tool(&self, name: &str, arguments: &Value) -> Result<Value, Value> {
        match name {
            "t3_project_list" => {
                let world = self.world.lock().unwrap();
                let projects: Vec<Value> = world.projects.iter().map(project_row).collect();
                Ok(json!({"projects": projects, "nextCursor": null}))
            }
            "t3_thread_list" => {
                let world = self.world.lock().unwrap();
                let cursor = arguments["cursor"].as_u64().unwrap_or(0) as usize;
                let rows: Vec<Value> = world.threads.iter().map(list_item).collect();
                let page: Vec<Value> = rows.iter().skip(cursor).take(2).cloned().collect();
                let next = (cursor + 2 < rows.len()).then_some(cursor + 2);
                Ok(
                    json!({"projectId": null, "currentThreadId": null, "threads": page,
                    "nextCursor": next, "total": rows.len()}),
                )
            }
            "t3_thread_read" => {
                let id = arguments["threadId"].as_str().unwrap();
                if self.broken.lock().unwrap().iter().any(|b| b == id) {
                    let said = format!(
                        "reading {id} failed at {}",
                        self.root.join("other").display()
                    );
                    return Err(json!({"code": -32603, "message": said}));
                }
                let world = self.world.lock().unwrap();
                let thread = world.threads.iter().find(|t| t["id"] == id).unwrap();
                Ok(
                    json!({"thread": detail(thread), "recentRuns": [], "items": [],
                    "nextPosition": 0, "hasMore": false}),
                )
            }
            "t3_thread_wait" => Ok(json!({"threadId": arguments["threadId"], "runId": "r",
                "status": "idle", "timedOut": true})),
            "t3_thread_launch" => {
                let mut world = self.world.lock().unwrap();
                let sequence = world.advance();
                let id = format!("launched-{sequence}");
                let project = arguments["projectId"].as_str().unwrap();
                self.create(&mut world, sequence, thread(&id, project, None));
                let started = arguments.get("message").is_some();
                Ok(json!({"threadId": id, "projectId": project,
                    "link": format!("https://app.t3.codes/threads/real-host-env/{id}"),
                    "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
                    "runId": started.then_some("r"), "status": started.then_some("starting")}))
            }
            _ => Err(json!({"code": -32602, "message": format!("Tool '{name}' not found")})),
        }
    }
}

/// `Project` as `t3_project_list` sends it.
fn project_row(project: &Value) -> Value {
    json!({"id": project["id"], "title": project["title"], "workspaceRoot": project["workspaceRoot"],
        "defaultModelSelection": null, "scripts": [], "createdAt": "2026-01-01T00:00:00.000Z",
        "updatedAt": "2026-01-01T00:00:00.000Z", "deletedAt": null})
}

/// The fields a thread's row has in a list and in a read.
fn row(thread: &Value) -> serde_json::Map<String, Value> {
    let id = thread["id"].as_str().unwrap();
    let row = json!({"threadId": id, "projectId": thread["projectId"], "title": thread["title"],
        "link": format!("[{}](https://app.t3.codes/threads/real-host-env/{id})", thread["title"]),
        "createdBy": "user", "creationSource": "web", "status": "idle", "latestRunId": null,
        "providerInstanceId": "codex", "model": "gpt-5.4", "runtimeMode": "full-access",
        "interactionMode": "default", "linkedPullRequest": null, "settled": false,
        "settledAt": null, "snoozed": false, "snoozedUntil": null,
        "parentThreadId": thread["lineage"]["parentThreadId"],
        "relationshipToParent": thread["lineage"]["relationshipToParent"], "itemCount": 1,
        "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z"});
    row.as_object().unwrap().clone()
}

/// `OrchestratorMcpThreadListItem`.
fn list_item(thread: &Value) -> Value {
    Value::Object(row(thread))
}

/// `OrchestratorMcpThreadDetail`.
fn detail(thread: &Value) -> Value {
    let mut detail = row(thread);
    let more = json!({"activeRunId": null, "titleRegeneration": null, "branch": null,
        "worktreePath": null, "runCount": 0, "pendingRequestCount": 0, "archived": false});
    detail.extend(more.as_object().unwrap().clone());
    Value::Object(detail)
}
