//! Agents' tool calls, end to end: raw `coop/t3/1` requests from Max's node play
//! the guest proxy's agent link, and Pau's host runs them on the mock T3's `/mcp` under its own
//! MCP credential, which it signs in for through a fake `t3` CLI.

use super::*;
use coop_core::store::AgentLinkStatus;
use coop_core::wire::t3::MAX_MCP_REQUEST;

/// What the friend's T3 Code says its calling agent may use.
const MODE_LIMIT: &str = "full-access/default";

impl Env {
    /// A `t3` CLI in Pau's T3 home that prints a new pairing code each run (`code-<n>`, id
    /// `p<n>`), as `t3 auth pairing create --json` does, and records its arguments.
    fn pairing_cli(&self) {
        self.slow_pairing_cli(0.0);
    }

    /// [`Self::pairing_cli`], taking `seconds` before it prints the code.
    fn slow_pairing_cli(&self, seconds: f64) {
        use std::os::unix::fs::PermissionsExt;
        let home = self.pau_t3_home();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> \"{runs}\"\nn=$(wc -l < \"{runs}\" | tr -d ' ')\n\
             sleep {seconds}\n\
             printf '{{\"id\":\"p%s\",\"credential\":\"code-%s\",\"scopes\":[],\"expiresAt\":\"x\"}}\\n' $n $n\n",
            runs = home.join("runs").display()
        );
        std::fs::write(bin.join("t3"), script).unwrap();
        std::fs::set_permissions(bin.join("t3"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn pau_cli_runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.pau_t3_home().join("runs"))
            .map(|runs| runs.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// `POST /mcp` from Max's node with these headers and body: the status and body.
    async fn raw_mcp(
        &self,
        path: &str,
        headers: Vec<(String, String)>,
        body: &[u8],
    ) -> (u16, String) {
        answer_of(self.send_mcp(path, headers, body.to_vec()).await).await
    }

    /// Sends `POST path` with `body` from Max's node; the stream its answer comes on. The body
    /// is written on its own, as the host reads it only once the call has its turn.
    async fn send_mcp(
        &self,
        path: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> RecvStream {
        let request = T3Request::Http {
            method: "POST".into(),
            path_and_query: path.into(),
            headers,
        };
        let (mut send, recv) = self.open(request).await;
        tokio::spawn(async move {
            // The host may answer before it read the whole body.
            let _ = send.write_all(&body).await;
            let _ = send.finish();
        });
        recv
    }

    /// A tool call from Max's node, marked as the agent link's, with `headers` besides.
    async fn send_call(&self, headers: &[(&str, &str)], message: &Value) -> RecvStream {
        let mut all = vec![("x-coop-auth".to_owned(), "link".to_owned())];
        all.extend(
            headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned())),
        );
        self.send_mcp("/mcp", all, message.to_string().into_bytes())
            .await
    }

    /// `body` to `path`, marked as the agent link's and nothing more.
    async fn linked_mcp(&self, path: &str, body: &[u8]) -> (u16, String) {
        let headers = vec![("x-coop-auth".to_owned(), "link".to_owned())];
        self.raw_mcp(path, headers, body).await
    }

    /// A tool call as the guest proxy sends it, marked `markers`.
    async fn marked_call(&self, markers: &[&str], message: &Value) -> (u16, String) {
        let mut headers = vec![
            (
                "accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
            ("content-type".to_owned(), "application/json".to_owned()),
            ("t3-mode-limit".to_owned(), MODE_LIMIT.to_owned()),
        ];
        headers.extend(
            markers
                .iter()
                .map(|m| ("x-coop-auth".to_owned(), (*m).to_owned())),
        );
        self.raw_mcp("/mcp", headers, message.to_string().as_bytes())
            .await
    }

    /// `name` called with `arguments` through the agent link: `(isError, the result's JSON)`.
    async fn call_tool(&self, name: &str, arguments: Value) -> (bool, Value) {
        let (status, body) = self
            .marked_call(&["link"], &tool_call(name, arguments))
            .await;
        assert_eq!(status, 200, "{name}: {body}");
        assert!(
            !body.contains("mcp-token") && !body.contains("real-host-env"),
            "{body}"
        );
        let answer: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(answer["id"], "call-1");
        let content = answer["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "one text and nothing else: {answer}");
        let text = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        (answer["result"]["isError"] == true, text)
    }

    fn pau_data(&self) -> std::path::PathBuf {
        self.dirs[1].path().join("data")
    }

    /// A credential Pau's node saved before, which T3 takes, with `days` left.
    fn save_credential(&self, token: &str, days: u64) {
        self.mock.state.accept_mcp_token(token);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expires_at = now + days * 24 * 60 * 60;
        let renew_at = expires_at.saturating_sub(3 * 24 * 60 * 60);
        let saved = json!({"accessToken": token, "expiresAt": expires_at, "renewAt": renew_at});
        std::fs::write(
            self.pau_data().join("t3-mcp-credential.json"),
            saved.to_string(),
        )
        .unwrap();
    }
}

/// The status and body answered on `recv`.
async fn answer_of(mut recv: RecvStream) -> (u16, String) {
    let T3Response::Http { status, .. } = read_frame(&mut recv).await.unwrap() else {
        panic!("not an HTTP answer");
    };
    let body = recv.read_to_end(1 << 24).await.unwrap();
    (status, String::from_utf8(body).unwrap())
}

/// The tool result answered on `recv`: `(isError, the result's JSON)`.
async fn result_of(recv: RecvStream) -> (bool, Value) {
    let (status, body) = answer_of(recv).await;
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    (
        answer["result"]["isError"] == true,
        serde_json::from_str(text).unwrap(),
    )
}

/// Whether the host reset `recv` rather than answer on it.
async fn cut(mut recv: RecvStream) -> bool {
    let answered = tokio::time::timeout(WAIT, read_frame::<T3Response>(&mut recv))
        .await
        .expect("answered or cut in time");
    answered.is_err()
}

fn tool_call(name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": "call-1", "method": "tools/call",
        "params": {"name": name, "arguments": arguments}})
}

fn thread_ids(result: &Value) -> BTreeSet<String> {
    result["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["threadId"].as_str().unwrap().to_owned())
        .collect()
}

/// Agents read what Max sees, under Pau's own MCP credential, signed in for once and only when
/// an agent first calls.
#[tokio::test]
async fn agents_read_what_the_friend_sees_with_the_hosts_own_credential() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let mut rpc = env.client.socket().await;
    rpc.subscribe_shell().await;
    assert!(
        env.pau_cli_runs().is_empty(),
        "nothing signs in before an agent calls"
    );
    assert_eq!(env.mock.state.mcp_tokens_issued(), 0);

    // Every project at once: T3's pages are walked, the hidden chat left out of rows and count.
    let (failed, listed) = env
        .call_tool("t3_thread_list", json!({"allProjects": true}))
        .await;
    assert!(!failed, "{listed}");
    assert_eq!(thread_ids(&listed), set(&["t-shared", "t-sub", "t-second"]));
    assert_eq!(listed["total"], 3);
    assert!(!listed.to_string().contains("t-hidden"));
    let calls = env.mock.state.mcp_calls();
    let cursors: Vec<&Value> = calls
        .iter()
        .map(|c| &c["params"]["arguments"]["cursor"])
        .collect();
    assert_eq!(cursors, [&Value::Null, &json!(2)], "two of T3's pages");

    let (failed, read) = env
        .call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
        .await;
    assert!(!failed, "{read}");
    assert_eq!(read["thread"]["threadId"], "t-shared");

    // What T3 got: Pau's MCP token and session, the policy's mode limit, nothing of Max's.
    for call in env.mock.state.mcp_calls() {
        let headers = &call["headers"];
        assert_eq!(headers["authorization"], "Bearer mcp-token-1");
        assert_eq!(headers["mcp-session-id"], call["session"]);
        assert_eq!(headers["mcp-protocol-version"], "2025-06-18");
        assert_eq!(headers["t3-mode-limit"], MODE_LIMIT);
        for never in ["origin", "cookie", "x-coop-auth"] {
            assert!(headers.get(never).is_none(), "{never}: {headers}");
        }
    }
    assert_eq!(
        env.mock.state.mcp_sessions_opened(),
        1,
        "one session, shared"
    );
    let runs = env.pau_cli_runs();
    assert_eq!(runs.len(), 1, "signed in once: {runs:?}");
    assert!(
        runs[0]
            .starts_with("auth pairing create --json --ttl 2m --label Co-op for T3 Code (agents)")
    );
    for scope in [
        "orchestration:read",
        "orchestration:operate",
        "settings:write",
        "source-control:write",
    ] {
        assert!(runs[0].contains(&format!("--scope {scope}")), "{scope}");
    }
    let saved = env.pau_data().join("t3-mcp-credential.json");
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .contains("mcp-token-1")
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Refused by the policy, never reaching T3: a tool no share allows, a hidden chat.
    let asked = env.mock.state.mcp_calls().len();
    let (failed, refused) = env
        .call_tool("t3_project_delete", json!({"projectId": "p-shared"}))
        .await;
    assert!(failed);
    assert_eq!(refused["code"], "capability_denied");
    let (failed, hidden) = env
        .call_tool("t3_thread_read", json!({"threadId": "t-hidden"}))
        .await;
    assert!(failed);
    assert_eq!(hidden["code"], "thread_not_found");
    assert!(!hidden.to_string().contains("p-other"));
    assert_eq!(env.mock.state.mcp_calls().len(), asked);

    // T3's own JSON-RPC error is a failure, with what it names of the host kept back.
    env.mock.state.break_thread("t-second");
    let (failed, broken) = env
        .call_tool("t3_thread_read", json!({"threadId": "t-second"}))
        .await;
    assert!(failed);
    assert_eq!(broken["code"], "invalid_request");
    assert!(!broken.to_string().contains("other"), "{broken}");

    // T3 restarted (sessions gone) and answering as an event stream: a new session, same answer.
    env.mock.state.forget_mcp_sessions();
    env.mock.state.answer_mcp_as_sse();
    let (failed, read) = env
        .call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
        .await;
    assert!(!failed, "{read}");
    assert_eq!(read["thread"]["threadId"], "t-shared");
    assert_eq!(env.mock.state.mcp_sessions_opened(), 2);
    assert_eq!(env.mock.state.mcp_tokens_issued(), 1);
    env.assert_no_credentials_crossed();
}

/// A saved credential is used as it is; one T3 refuses is signed in for anew, once, and revoked.
/// Refused again right away, Pau's revocation stands for now and Max gets an honest 503.
#[tokio::test]
async fn a_refused_credential_is_renewed_but_not_again_and_again() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.save_credential("saved-token", 30);
    let read = || env.call_tool("t3_thread_read", json!({"threadId": "t-shared"}));
    assert!(!read().await.0);
    assert!(env.pau_cli_runs().is_empty(), "the saved one serves");

    env.mock.state.revoke_mcp_tokens();
    assert!(!read().await.0);
    assert_eq!(env.mock.state.mcp_tokens_issued(), 1);
    assert_eq!(env.pau_cli_runs().len(), 1);
    assert!(env.mock.state.log().contains("/oauth/mcp/revoke"));
    let saved = std::fs::read_to_string(env.pau_data().join("t3-mcp-credential.json")).unwrap();
    assert!(saved.contains("mcp-token-1"));

    env.mock.state.revoke_mcp_tokens();
    let message = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    let (status, body) = env.marked_call(&["link"], &message).await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(env.pau_cli_runs().len(), 1);
}

/// A credential close to the end of T3's 30 days is replaced on its next use, and the one it
/// replaces revoked.
#[tokio::test]
async fn a_credential_near_its_end_is_replaced_and_revoked() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.save_credential("ending-token", 2);
    let (failed, _) = env
        .call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
        .await;
    assert!(!failed);
    assert_eq!(env.pau_cli_runs().len(), 1);
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(call["headers"]["authorization"], "Bearer mcp-token-1");
    assert!(!env.mock.state.takes_mcp_token("ending-token"));
}

/// Only a single `link` marker opens `/mcp`, `/mcp` takes nothing but one tool call, and a
/// `link` request opens nothing else. None of it reaches T3 or signs in.
#[tokio::test]
async fn only_the_agent_link_calls_tools_and_it_reaches_nothing_else() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    for markers in [
        &[][..],
        &["client"],
        &["none"],
        &["url-token"],
        &["link", "link"],
        &["link", "client"],
        &["Link"],
    ] {
        let (status, _) = env.marked_call(markers, &read).await;
        assert_eq!(status, 401, "{markers:?}");
    }
    for (path, marker) in [
        ("/api/orchestration/shell", "link"),
        ("/.well-known/t3/environment", "link"),
        (ASSET, "link"),
    ] {
        let (status, _, body) = env.raw(path, marker).await;
        assert_eq!(status, 401, "{path}: {body}");
    }
    let (answer, ..) = env.raw_socket("/ws?orchestrationProtocol=2", "link").await;
    assert!(
        matches!(answer, T3Response::Http { status: 401, .. }),
        "{answer:?}"
    );

    let rpc_error = |body: &str| -> i64 {
        let answer: Value = serde_json::from_str(body).unwrap();
        answer["error"]["code"].as_i64().unwrap()
    };
    for (body, code) in [
        (&b"not json"[..], -32700),
        (br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#, -32601),
        (
            br#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"t3_thread_read"}}"#,
            -32600,
        ),
        (
            br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"arguments":{}}}"#,
            -32602,
        ),
    ] {
        let (status, answer) = env.linked_mcp("/mcp", body).await;
        assert_eq!((status, rpc_error(&answer)), (200, code), "{answer}");
    }
    let mut huge = read.to_string().into_bytes();
    huge.resize(MAX_MCP_REQUEST + 1, b' ');
    assert_eq!(env.linked_mcp("/mcp", &huge).await.0, 413);
    // A query is no tool call either.
    let (status, _) = env
        .linked_mcp("/mcp?x=1", read.to_string().as_bytes())
        .await;
    assert_eq!(status, 401);

    assert!(env.mock.state.mcp_calls().is_empty());
    assert!(env.pau_cli_runs().is_empty());
}

/// A chat an agent starts is Max's, as one he starts in the app: under a selected-chats share it
/// shows for him afterwards. Its retry key is made his own, and the approval cap holds its runs.
#[tokio::test]
async fn a_chat_an_agent_starts_is_the_friends() {
    let mut policy = share(Preset::ReplyAndNewChats, selected(&["t-shared"]));
    policy.share.require_approval = true;
    let env = Env::new(policy).await;
    env.pairing_cli();
    let (failed, launched) = env
        .call_tool(
            "t3_thread_launch",
            json!({"projectId": "p-shared", "title": "x", "message": "hi",
                "clientRequestId": "retry-1"}),
        )
        .await;
    assert!(!failed, "{launched}");
    let id = launched["threadId"].as_str().unwrap().to_owned();
    assert!(
        launched["link"]
            .as_str()
            .unwrap()
            .starts_with("<t3-thread://")
    );
    assert_eq!(env.created_threads("p-shared"), set(&[id.as_str()]));

    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(
        call["headers"]["t3-mode-limit"],
        "approval-required/default"
    );
    let key = call["params"]["arguments"]["clientRequestId"]
        .as_str()
        .unwrap();
    assert!(
        key.starts_with("coop:") && !key.contains("retry-1"),
        "{key}"
    );

    // It is Max's to use right after the answer.
    let (failed, read) = env
        .call_tool("t3_thread_read", json!({"threadId": id}))
        .await;
    assert!(!failed, "{read}");
    assert_eq!(read["thread"]["threadId"], id.as_str());

    env.mock.state.remove_thread(&id);
    until("the deleted chat is withdrawn", || async {
        let path = format!("/api/orchestration/threads/{id}/bounded");
        (env.client.get(&path).await.0 == 404).then_some(())
    })
    .await;
    let (failed, read) = env
        .call_tool("t3_thread_read", json!({"threadId": id}))
        .await;
    assert!(failed, "{read}");
    assert_eq!(env.created_threads("p-shared"), set(&[id.as_str()]));
}

/// T3's update for a new chat may come before its answer makes the chat the friend's: withheld
/// then, it makes the friend's shell reload once, on the same socket, when the chat is theirs.
/// So for an agent's launch, and for a fork, answered on the shell's own socket.
#[tokio::test]
async fn a_chat_t3_reports_before_its_answer_still_shows() {
    let chats = selected(&["t-shared", "t-second"]);
    let env = Env::new(share(Preset::ReplyAndNewChats, chats)).await;
    env.pairing_cli();
    let mut rpc = env.client.socket().await;

    let (shell, _) = rpc.subscribe_shell().await;
    env.mock.state.hold_answers(true);
    // Without a message the launch starts no run, whose updates would show the chat.
    let launch = json!({"projectId": "p-shared", "title": "x"});
    let ((failed, launched), ()) = tokio::join!(env.call_tool("t3_thread_launch", launch), async {
        withheld(&env, &mut rpc, shell, "launched-").await;
        env.mock.state.hold_answers(false);
    });
    assert!(!failed, "{launched}");
    assert_eq!(launched["runId"], Value::Null);
    let id = launched["threadId"].as_str().unwrap();
    let shell = reloads_for(&env, &mut rpc, shell, id).await;

    env.mock.state.hold_answers(true);
    let fork = json!({"type": "thread.fork", "commandId": "c", "sourceThreadId": "t-shared",
        "targetThreadId": "t-fork", "sourcePoint": {"type": "latest_stable"}});
    let fork = rpc.request("orchestration.dispatchCommand", fork).await;
    withheld(&env, &mut rpc, shell, "t-fork").await;
    env.mock.state.hold_answers(false);
    let forked = rpc.next(fork, "Exit").await;
    assert!(success(&forked["exit"]), "{forked}");
    reloads_for(&env, &mut rpc, shell, "t-fork").await;
}

/// Waits until T3 has created the chat whose id starts with `id`, and the friend's socket has
/// judged its update: the next chunk of their `shell` is of a chat updated later.
async fn withheld(env: &Env, rpc: &mut Rpc<'_>, shell: u64, id: &str) {
    until("T3 has the chat", || async {
        let projects = env.pau.projects().await.unwrap();
        let mut threads = projects.iter().flat_map(|project| &project.threads);
        threads.any(|t| t.id.starts_with(id)).then_some(())
    })
    .await;
    next_is_marker(env, rpc, shell).await;
    assert!(
        env.created_threads("p-shared")
            .iter()
            .all(|t| !t.starts_with(id))
    );
}

/// T3 updates `t-second`, which the friend sees: that is the next chunk of their `shell`.
async fn next_is_marker(env: &Env, rpc: &mut Rpc<'_>, shell: u64) {
    env.mock.state.move_thread("t-second", "p-shared");
    let marker = rpc.next(shell, "Chunk").await;
    assert_eq!(marker["values"][0]["thread"]["id"], "t-second", "{marker}");
}

/// The friend's `shell` must reload, once; as their T3 Code does, it then subscribes again on
/// the same socket, and the new shell has chat `id`.
async fn reloads_for(env: &Env, rpc: &mut Rpc<'_>, shell: u64, id: &str) -> u64 {
    let reload = rpc.next(shell, "Chunk").await;
    assert_eq!(reload["values"], json!([{"kind": "snapshot-required"}]));
    next_is_marker(env, rpc, shell).await;
    let loaded = http_shell(&env.client).await;
    assert!(ids(&loaded["threads"]).contains(id), "{loaded}");

    rpc.send(json!({"_tag": "Interrupt", "requestId": shell}))
        .await;
    let (shell, snapshot) = rpc.subscribe_shell().await;
    assert!(ids(&snapshot["threads"]).contains(id), "{snapshot}");
    next_is_marker(env, rpc, shell).await;
    shell
}

/// A call whose share narrows while T3 works on it is cut off, as forwarded requests are.
#[tokio::test]
async fn narrowing_the_share_cuts_a_call_in_flight() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.mock.state.hold_waits(Duration::from_secs(5));
    let message = tool_call("t3_thread_wait", json!({"threadId": "t-shared"}));
    let request = T3Request::Http {
        method: "POST".into(),
        path_and_query: "/mcp".into(),
        headers: vec![("x-coop-auth".into(), "link".into())],
    };
    let (mut send, mut recv) = env.open(request).await;
    send.write_all(message.to_string().as_bytes())
        .await
        .unwrap();
    send.finish().unwrap();
    until("T3 runs the wait", || async {
        (!env.mock.state.mcp_calls().is_empty()).then_some(())
    })
    .await;
    env.set_share(share(Preset::ReadOnly, selected(&["t-second"])));
    let answered = tokio::time::timeout(WAIT, read_frame::<T3Response>(&mut recv))
        .await
        .expect("cut off in time");
    assert!(answered.is_err(), "reset, not answered: {answered:?}");
}

/// A friend's agents run a few calls at once; the rest wait their turn and are answered too.
#[tokio::test]
async fn a_friends_agents_run_a_few_calls_at_once() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.mock.state.hold_waits(Duration::from_millis(800));
    let waits = (0..12).map(|_| env.call_tool("t3_thread_wait", json!({"threadId": "t-shared"})));
    let answers = futures_util::future::join_all(waits).await;
    assert!(answers.iter().all(|(failed, _)| !failed));
    assert_eq!(env.mock.state.mcp_most_running(), 8);
}

/// Max's T3 Code links Pau's environment through Max's guest proxy and its agent calls a tool:
/// the sign-in as T3's linker does it, the guest's own MCP session, and Pau's host answering
/// from the mock T3 behind it, filtered.
#[tokio::test]
async fn a_linked_t3_code_calls_tools_through_both_proxies() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    // Max's T3 Code: "Linked environments" on, and a CLI whose `environment link` reads the
    // code on stdin and succeeds once signed in (the test signs in for it).
    let max_t3 = env.dirs[2].path().join("t3");
    std::fs::create_dir_all(max_t3.join("userdata")).unwrap();
    std::fs::write(
        max_t3.join("userdata/settings.json"),
        json!({"linkedEnvironmentsEnabled": true}).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(max_t3.join("bin")).unwrap();
    let (input, signed_in) = (max_t3.join("stdin"), max_t3.join("signed-in"));
    let script = format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"environment link\" ]; then\ncat > \"{}\"\n\
         while [ ! -f \"{}\" ]; do sleep 0.02; done\nfi\n",
        input.display(),
        signed_in.display()
    );
    std::fs::write(max_t3.join("bin/t3"), script).unwrap();
    std::fs::set_permissions(
        max_t3.join("bin/t3"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // Any change wakes the linker.
    env.max.set_display_name("Max again").unwrap();
    let origin = format!("http://localhost:{}", env.client.port);
    let code = until("Max's node links Pau", || async {
        let line = std::fs::read_to_string(&input).ok()?;
        let code = line
            .strip_prefix(&format!("{origin} "))?
            .strip_suffix('\n')?;
        Some(code.to_owned())
    })
    .await;

    // T3's linker (`PeerLinks.ts`): register, decide with the code, exchange.
    let http = reqwest::Client::new();
    let redirect = "http://127.0.0.1/t3code-peer-link";
    let registered: Value = http
        .post(format!("{origin}/oauth/mcp/register"))
        .json(
            &json!({"client_name": "T3 Code · Max", "redirect_uris": [redirect],
            "software_id": "t3code-peer-link"}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = registered["client_id"].as_str().unwrap();
    let verifier = "verifier-of-43-characters-at-least-xxxxxxxx";
    let challenge = {
        use base64::Engine;
        use sha2::Digest;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier))
    };
    let decided: Value = http
        .post(format!("{origin}/oauth/mcp/decision"))
        .json(&json!({
            "authorization": {"response_type": "code", "client_id": client_id,
                "redirect_uri": redirect, "code_challenge": challenge,
                "code_challenge_method": "S256", "state": "state-of-the-linker",
                "resource": format!("{origin}/mcp")},
            "decision": {"_tag": "pairing-code", "access": "full-access", "code": code},
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let redirected = url::Url::parse(decided["redirectTo"].as_str().unwrap()).unwrap();
    let authorization = redirected
        .query_pairs()
        .find(|(key, _)| key == "code")
        .unwrap()
        .1
        .into_owned();
    let issued: Value = http
        .post(format!("{origin}/oauth/mcp/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &authorization),
            ("redirect_uri", redirect),
            ("client_id", client_id),
            ("code_verifier", verifier),
            ("resource", &format!("{origin}/mcp")),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = issued["access_token"].as_str().unwrap();
    std::fs::write(&signed_in, "").unwrap();
    until("the link is made", || async {
        let linked = env.max.friend(&env.pau.id())?.agent_link == AgentLinkStatus::Linked;
        linked.then_some(())
    })
    .await;

    // `PeerMcpClient.ts`: initialize, notifications/initialized, tools/call.
    let post = |session: Option<&str>, message: Value| {
        let mut request = http
            .post(format!("{origin}/mcp"))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("t3-mode-limit", "approval-required/default")
            .json(&message);
        if let Some(session) = session {
            request = request
                .header("mcp-session-id", session)
                .header("mcp-protocol-version", "2025-06-18");
        }
        request.send()
    };
    let initialized = post(
        None,
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "t3code-peer", "version": "1"}}}),
    )
    .await
    .unwrap();
    assert_eq!(initialized.status(), 200);
    let session = initialized.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let notified = post(
        Some(&session),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await
    .unwrap();
    assert_eq!(notified.status(), 202);
    let answer = post(
        Some(&session),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "t3_thread_list", "arguments": {"allProjects": true}}}),
    )
    .await
    .unwrap();
    assert_eq!(answer.status(), 200);
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["id"], 1);
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    let listed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(thread_ids(&listed), set(&["t-shared", "t-sub", "t-second"]));
    assert!(!text.contains("t-hidden") && !text.contains("real-host-env"));

    // Max's session and token stayed with Max's proxy: T3 saw Pau's, and Max's mode limit.
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(call["headers"]["authorization"], "Bearer mcp-token-1");
    assert_eq!(
        call["headers"]["t3-mode-limit"],
        "approval-required/default"
    );
    assert_ne!(call["session"], session.as_str());
    assert!(!env.mock.state.log().contains(token));
}

/// A call's body is read only once the call runs, and only a few calls wait for that: with every
/// turn taken by waits, an oversized body is not even looked at, and one call more than may
/// wait is turned away at once.
#[tokio::test]
async fn bodies_wait_unread_for_their_turn_and_few_calls_wait() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.mock.state.hold_waits(Duration::from_secs(8));
    let wait = tool_call("t3_thread_wait", json!({"threadId": "t-shared"}));
    let mut running = Vec::new();
    for _ in 0..8 {
        running.push(env.send_call(&[], &wait).await);
    }
    until("8 waits run", || async {
        (env.mock.state.mcp_most_running() == 8).then_some(())
    })
    .await;
    let mut huge = wait.to_string().into_bytes();
    huge.resize(MAX_MCP_REQUEST + 1, b' ');
    let headers = vec![("x-coop-auth".to_owned(), "link".to_owned())];
    let mut oversized = env.send_mcp("/mcp", headers, huge).await;
    let early = tokio::time::timeout(
        Duration::from_secs(1),
        read_frame::<T3Response>(&mut oversized),
    );
    assert!(early.await.is_err(), "read before the call had its turn");
    // Each call is admitted on its own stream, so not in the order sent: which of the eight is
    // turned away is up to the host.
    let mut more = Vec::new();
    for _ in 0..8 {
        more.push(env.send_call(&[], &wait).await);
    }
    let answers = futures_util::future::join_all(more.into_iter().map(answer_of)).await;
    let (busy, waited): (Vec<_>, Vec<_>) =
        answers.into_iter().partition(|(status, _)| *status == 429);
    assert_eq!(busy.len(), 1, "{busy:?}");
    for (status, body) in waited {
        assert_eq!(status, 200, "{body}");
        let answer: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(answer["result"]["isError"], false, "{body}");
    }

    for recv in running {
        assert!(!result_of(recv).await.0);
    }
    assert_eq!(answer_of(oversized).await.0, 413);
}

/// Many first calls at once share one sign-in.
#[tokio::test]
async fn concurrent_first_calls_sign_in_once() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.slow_pairing_cli(0.5);
    let reads = (0..6).map(|_| env.call_tool("t3_thread_read", json!({"threadId": "t-shared"})));
    let answers = futures_util::future::join_all(reads).await;
    assert!(answers.iter().all(|(failed, _)| !failed));
    assert_eq!(env.pau_cli_runs().len(), 1);
    assert_eq!(env.mock.state.mcp_tokens_issued(), 1);
}

/// A sign-in under way finishes even when the call that started it is cut off, and the next
/// call uses what it got.
#[tokio::test]
async fn a_call_cut_off_does_not_cut_its_sign_in_short() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.slow_pairing_cli(1.0);
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    let call = env.send_call(&[], &read).await;
    until("the CLI runs", || async {
        (!env.pau_cli_runs().is_empty()).then_some(())
    })
    .await;
    env.set_share(share(Preset::ReadOnly, selected(&["t-second"])));
    assert!(cut(call).await);
    env.set_share(share(Preset::ReadOnly, ChatScope::All));
    until("the sign-in completes", || async {
        (env.mock.state.mcp_tokens_issued() == 1).then_some(())
    })
    .await;
    assert!(
        !env.call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
            .await
            .0
    );
    assert_eq!(env.pau_cli_runs().len(), 1);
}

/// A sign-in that fails after the CLI minted its code revokes the code.
#[tokio::test]
async fn a_failed_sign_in_revokes_its_pairing_code() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.mock.state.refuse_mcp_decisions();
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    assert_eq!(env.marked_call(&["link"], &read).await.0, 503);
    let runs = env.pau_cli_runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs[1].starts_with("auth pairing revoke p1 "), "{runs:?}");
}

/// Another instance of the app on the same data dir signed in meanwhile: its token is taken,
/// not replaced.
#[tokio::test]
async fn a_credential_saved_meanwhile_is_taken_not_replaced() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let read = || env.call_tool("t3_thread_read", json!({"threadId": "t-shared"}));
    assert!(!read().await.0);
    env.mock.state.revoke_mcp_tokens();
    env.save_credential("other-instance", 30);
    assert!(!read().await.0);
    assert_eq!(env.pau_cli_runs().len(), 1);
    assert!(env.mock.state.takes_mcp_token("other-instance"));
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(call["headers"]["authorization"], "Bearer other-instance");
}

/// A paused friend's agents reach neither T3 nor its CLI.
#[tokio::test]
async fn a_paused_friend_reaches_neither_t3_nor_its_cli() {
    let mut policy = share(Preset::ReadOnly, ChatScope::All);
    policy.paused = true;
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.set_share(policy);
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    let (status, body) = env.marked_call(&["link"], &read).await;
    assert_ne!(status, 200, "{body}");
    assert!(env.mock.state.mcp_calls().is_empty());
    assert!(env.pau_cli_runs().is_empty());
}

/// T3 gets exactly the tool's name and the arguments the policy let through: nothing else of
/// the request's params.
#[tokio::test]
async fn t3_gets_only_the_judged_params() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let message = json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
        "name": "t3_thread_read", "arguments": {"threadId": "t-shared"},
        "_meta": {"progressToken": "p"}, "task": {"ttl": 1}}});
    assert!(!result_of(env.send_call(&[], &message).await).await.0);
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(
        call["params"],
        json!({"name": "t3_thread_read", "arguments": {"threadId": "t-shared"}})
    );
}

/// The mode limit reaches T3 as the policy gives it; a malformed or repeated one is refused
/// before T3.
#[tokio::test]
async fn mode_limits_are_judged_before_t3() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    assert!(!result_of(env.send_call(&[], &read).await).await.0);
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(
        call["headers"]["t3-mode-limit"], "full-access/default",
        "none narrows nothing"
    );
    let limited = [("t3-mode-limit", "auto/plan")];
    assert!(!result_of(env.send_call(&limited, &read).await).await.0);
    let call = env.mock.state.mcp_calls().pop().unwrap();
    assert_eq!(call["headers"]["t3-mode-limit"], "auto/plan");
    let asked = env.mock.state.mcp_calls().len();
    for headers in [
        &[("t3-mode-limit", "bogus")][..],
        &[
            ("t3-mode-limit", "auto/plan"),
            ("t3-mode-limit", "auto/plan"),
        ],
    ] {
        let (failed, refused) = result_of(env.send_call(headers, &read).await).await;
        assert!(failed);
        assert_eq!(refused["code"], "invalid_request", "{headers:?}");
    }
    assert_eq!(env.mock.state.mcp_calls().len(), asked);
}

/// T3 down is 503; T3 answering anything but a tool result is 502.
#[tokio::test]
async fn t3_trouble_is_the_hosts_own_5xx() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    let read = tool_call("t3_thread_read", json!({"threadId": "t-shared"}));
    assert!(
        !env.call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
            .await
            .0
    );
    env.mock.state.misnumber_mcp();
    assert_eq!(env.marked_call(&["link"], &read).await.0, 502);
    env.mock
        .state
        .fail_mcp(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(env.marked_call(&["link"], &read).await.0, 502);
    env.mock.stop().await;
    assert_eq!(env.marked_call(&["link"], &read).await.0, 503);
    env.mock.restart().await;
}

/// The share narrowing while the host walks T3's pages cuts the call.
#[tokio::test]
async fn narrowing_between_pages_cuts_the_call() {
    let env = Env::new(share(Preset::ReadOnly, ChatScope::All)).await;
    env.pairing_cli();
    env.mock.state.hold_pages(Duration::from_secs(5));
    let list = tool_call("t3_thread_list", json!({"allProjects": true}));
    let call = env.send_call(&[], &list).await;
    until("T3 is asked for the second page", || async {
        (env.mock.state.mcp_calls().len() == 2).then_some(())
    })
    .await;
    env.set_share(share(Preset::ReadOnly, selected(&["t-second"])));
    assert!(cut(call).await);
}

/// A chat a call started that cannot be recorded as the friend's: the answer is not delivered.
#[tokio::test]
async fn a_chat_that_cannot_be_recorded_is_not_answered() {
    let env = Env::new(share(Preset::ReplyAndNewChats, selected(&["t-shared"]))).await;
    env.pairing_cli();
    assert!(
        !env.call_tool("t3_thread_read", json!({"threadId": "t-shared"}))
            .await
            .0
    );
    // Pau's state can no longer be written.
    let state = env.pau_data().join("state.json");
    std::fs::remove_file(&state).unwrap();
    std::fs::create_dir(&state).unwrap();
    let launch = tool_call(
        "t3_thread_launch",
        json!({"projectId": "p-shared", "title": "x"}),
    );
    let (status, body) = env.marked_call(&["link"], &launch).await;
    assert_eq!(status, 500, "{body}");
    assert!(env.created_threads("p-shared").is_empty());
}
