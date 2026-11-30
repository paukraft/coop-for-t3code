//! The agent link: T3 Code's server links Pau's environment through `t3 environment link`, signs
//! in at the proxy, and sends its agents' tool calls to `/mcp`. The fake `t3` CLI needs unix.

use super::*;
use coop_core::store::{AgentLink, AgentLinkStatus};
use coop_core::wire::t3::MAX_MCP_REQUEST;

/// Where T3 Code's server sends the request the linker is pointed at.
const LINK_REDIRECT_URI: &str = "http://127.0.0.1/t3code-peer-link";
/// `--access` as coop links.
const LINK_ACCESS: &str = "full-access";

impl Setup {
    /// Max's T3 Code home.
    fn t3_home(&self) -> std::path::PathBuf {
        self.max.dir.path().join("t3")
    }

    /// The origin T3 Code's server is given: the proxy as `localhost`.
    fn link_origin(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    fn link_url(&self, path: &str) -> String {
        format!("{}{path}", self.link_origin())
    }

    /// Sets T3 Code's "Linked environments" as its app does.
    fn linked_environments(&self, on: bool) {
        let userdata = self.t3_home().join("userdata");
        std::fs::create_dir_all(&userdata).unwrap();
        let settings = json!({ "linkedEnvironmentsEnabled": on });
        std::fs::write(userdata.join("settings.json"), settings.to_string()).unwrap();
    }

    /// Installs a `t3` CLI in Max's T3 home that records each run's arguments. A link run also
    /// records what it read on stdin, then waits until [`Self::release_cli`] (signing in, as the
    /// real one does, is the test's part), then succeeds or fails saying `fails`.
    fn fake_cli(&self, fails: Option<&str>) {
        use std::os::unix::fs::PermissionsExt;
        let home = self.t3_home();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fail = match fails {
            Some(message) => format!("echo '{message}' >&2\nexit 1\n"),
            None => String::new(),
        };
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> \"{runs}\"\n\
             if [ \"$1 $2\" = \"environment link\" ]; then\n\
             cat >> \"{stdin}\"\n\
             while [ ! -f \"{go}\" ]; do sleep 0.02; done\nrm \"{go}\"\n{fail}fi\n",
            runs = home.join("runs").display(),
            stdin = home.join("stdin").display(),
            go = home.join("go").display(),
        );
        std::fs::write(bin.join("t3"), script).unwrap();
        std::fs::set_permissions(bin.join("t3"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Lets the link run waiting in the fake CLI finish.
    fn release_cli(&self) {
        std::fs::write(self.t3_home().join("go"), "").unwrap();
    }

    /// The arguments of every CLI run so far.
    fn cli_runs(&self) -> Vec<String> {
        self.t3_lines("runs")
    }

    fn t3_lines(&self, file: &str) -> Vec<String> {
        std::fs::read_to_string(self.t3_home().join(file))
            .map(|lines| lines.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// The link run's command line: no pairing code on it.
    fn link_run(&self) -> String {
        format!(
            "environment link --from - --access {LINK_ACCESS} --base-dir {}",
            self.t3_home().display()
        )
    }

    /// The unlink run for Pau's environment, by the id this pair derives.
    fn unlink_run(&self) -> String {
        format!(
            "environment unlink {} --base-dir {}",
            environment_id(&self.pau, &self.max),
            self.t3_home().display()
        )
    }

    fn agent_link(&self) -> AgentLink {
        self.max
            .store()
            .read(|state| state.friends[&self.pau.id()].guest.agent_link.clone())
    }

    /// Waits for link attempt `n` (1-based) to reach the CLI, and returns the pairing code it
    /// got on stdin.
    async fn link_code(&self, n: usize) -> String {
        eventually("the CLI links", || self.t3_lines("stdin").len() >= n).await;
        let line = self.t3_lines("stdin")[n - 1].clone();
        let code = line.strip_prefix(&format!("{} ", self.link_origin()));
        code.unwrap_or_else(|| panic!("unexpected link input: {line}"))
            .to_owned()
    }

    /// Lets link attempt `n` finish with T3 Code's sign-in, as the real CLI does; the link
    /// token.
    async fn link(&self, n: usize) -> String {
        let code = self.link_code(n).await;
        let token = self.sign_in(&code).await;
        self.release_cli();
        eventually("linked", || {
            self.agent_link().status == AgentLinkStatus::Linked
        })
        .await;
        token
    }

    /// Pau's environment linked for Max's agents by Max's node: the client and link tokens.
    async fn linked() -> (Self, String, String) {
        let setup = Self::new().await;
        setup.fake_cli(None);
        setup.linked_environments(true);
        let token = setup.pair().await;
        let link_token = setup.link(1).await;
        (setup, token, link_token)
    }

    async fn register(&self) -> String {
        let registered = self
            .http
            .post(self.link_url("/oauth/mcp/register"))
            .json(&json!({
                "client_name": "T3 Code · Max's Mac",
                "redirect_uris": [LINK_REDIRECT_URI],
                "software_id": "t3code-peer-link",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(registered.status(), 201);
        let registered: Value = registered.json().await.unwrap();
        registered["client_id"].as_str().unwrap().to_owned()
    }

    /// The linker's decision request, with `authorization` fields replaced by `changes`.
    async fn decide(&self, client_id: &str, code: &str, changes: Value) -> reqwest::Response {
        let mut authorization = json!({
            "response_type": "code",
            "client_id": client_id,
            "redirect_uri": LINK_REDIRECT_URI,
            "code_challenge": challenge(VERIFIER),
            "code_challenge_method": "S256",
            "state": "state-22-chars-xxxxxxx",
            "resource": self.link_url("/mcp"),
        });
        for (name, value) in changes.as_object().unwrap() {
            authorization[name] = value.clone();
        }
        self.http
            .post(self.link_url("/oauth/mcp/decision"))
            .json(&json!({
                "authorization": authorization,
                "decision": {"_tag": "pairing-code", "access": LINK_ACCESS, "code": code},
            }))
            .send()
            .await
            .unwrap()
    }

    /// The authorization code an approved decision redirects with.
    async fn approve(&self, client_id: &str, code: &str) -> String {
        let decided = self.decide(client_id, code, json!({})).await;
        assert_eq!(decided.status(), 200);
        let decided: Value = decided.json().await.unwrap();
        let redirect = url::Url::parse(decided["redirectTo"].as_str().unwrap()).unwrap();
        let query: BTreeMap<String, String> = redirect.query_pairs().into_owned().collect();
        assert_eq!(query["state"], "state-22-chars-xxxxxxx", "state echoed");
        query["code"].clone()
    }

    async fn exchange(&self, form: &[(&str, &str)]) -> reqwest::Response {
        self.http
            .post(self.link_url("/oauth/mcp/token"))
            .form(form)
            .send()
            .await
            .unwrap()
    }

    /// The linker's token request for `code`, with `verifier`.
    async fn token_for(&self, client_id: &str, code: &str, verifier: &str) -> reqwest::Response {
        let resource = self.link_url("/mcp");
        self.exchange(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", LINK_REDIRECT_URI),
            ("client_id", client_id),
            ("code_verifier", verifier),
            ("resource", &resource),
        ])
        .await
    }

    /// Signs in as T3 Code's server does with the link pairing `code`; the link token.
    async fn sign_in(&self, code: &str) -> String {
        let client_id = self.register().await;
        let authorization = self.approve(&client_id, code).await;
        let token = self.token_for(&client_id, &authorization, VERIFIER).await;
        assert_eq!(token.status(), 200);
        let token: Value = token.json().await.unwrap();
        token["access_token"].as_str().unwrap().to_owned()
    }

    async fn revoke(&self, token: &str) -> reqwest::Response {
        self.http
            .post(self.link_url("/oauth/mcp/revoke"))
            .form(&[("token", token)])
            .send()
            .await
            .unwrap()
    }

    /// A `POST /mcp` as T3 Code's server sends it.
    async fn mcp(&self, token: &str, session: Option<&str>, message: &Value) -> reqwest::Response {
        let mut request = self
            .http
            .post(self.link_url("/mcp"))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("t3-mode-limit", "approval-required/default")
            .json(message);
        if let Some(session) = session {
            request = request
                .header("mcp-session-id", session)
                .header("mcp-protocol-version", "2025-06-18");
        }
        request.send().await.unwrap()
    }

    /// `initialize` and `notifications/initialized`; the session.
    async fn mcp_session(&self, token: &str) -> String {
        let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "t3code-peer", "version": "1"}}});
        let initialized = self.mcp(token, None, &initialize).await;
        assert_eq!(initialized.status(), 200);
        let session = initialized.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let notified = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let notified = self.mcp(token, Some(&session), &notified).await;
        assert_eq!(notified.status(), 202);
        session
    }
}

/// The PKCE verifier every test sign-in uses.
const VERIFIER: &str = "verifier-of-43-characters-at-least-xxxxxxxx";

fn challenge(verifier: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier))
}

fn tool_call(name: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": {"threadId": "t1"}}})
}

/// Max's T3 Code paired with Pau and able to link: the first link attempt starts, and waits
/// in the fake CLI.
async fn waiting_to_link() -> Setup {
    let setup = Setup::new().await;
    setup.fake_cli(None);
    setup.linked_environments(true);
    setup.pair().await;
    setup
}

#[tokio::test]
async fn links_for_agents_once_t3_code_has_the_friend_and_relinks_by_stdin() {
    let setup = Setup::new().await;
    setup.fake_cli(None);
    setup.linked_environments(true);
    // Not in T3 Code yet: nothing to link.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(setup.cli_runs().is_empty());
    assert_eq!(setup.agent_link().status, AgentLinkStatus::NotLinked);

    setup.pair().await;
    let code = setup.link_code(1).await;
    // The code reached the CLI on stdin only: nothing else on this computer can read it.
    assert_eq!(setup.cli_runs(), [setup.link_run()]);
    assert!(!setup.cli_runs().concat().contains(&code));
    let link_token = setup.sign_in(&code).await;
    // Signed in, but the link is not made until the CLI says so.
    assert_eq!(
        setup.mcp(&link_token, None, &tool_call("x")).await.status(),
        401
    );
    setup.release_cli();
    eventually("linked", || {
        setup.max.friend(&setup.pau.id()).unwrap().agent_link == AgentLinkStatus::Linked
    })
    .await;
    assert!(setup.agent_link().held);
    setup.mcp_session(&link_token).await;

    // Linked again on request: T3 Code's link is replaced, so it is unlinked first (stdin mode
    // keeps one it holds), under this pair's own id.
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    let relinked = setup.link(2).await;
    assert_eq!(
        setup.cli_runs(),
        [setup.link_run(), setup.unlink_run(), setup.link_run()]
    );
    assert_eq!(
        setup.mcp(&link_token, None, &tool_call("x")).await.status(),
        401,
        "replaced"
    );
    setup.mcp_session(&relinked).await;

    // Removing Pau unlinks them in T3 Code, by the same id.
    assert!(setup.max.remove_friend(&setup.pau.id()).unwrap());
    eventually("unlinked in T3 Code", || {
        setup.cli_runs().len() == 4 && setup.cli_runs()[3] == setup.unlink_run()
    })
    .await;
}

#[tokio::test]
async fn a_friend_removed_mid_link_is_unlinked() {
    let setup = waiting_to_link().await;
    setup.link_code(1).await;
    assert!(setup.max.remove_friend(&setup.pau.id()).unwrap());
    eventually("unlinked in T3 Code", || {
        setup.cli_runs().last() == Some(&setup.unlink_run())
    })
    .await;
}

#[tokio::test]
async fn links_when_t3_code_can_and_retries_failures_only_later() {
    let setup = Setup::new().await;
    setup.fake_cli(Some("Linked environments says no"));
    setup.linked_environments(false);
    setup.pair().await;
    eventually("waits for the setting", || {
        setup.agent_link().status == AgentLinkStatus::NeedsLinkedEnvironments
    })
    .await;
    assert!(
        setup.cli_runs().is_empty(),
        "not tried while T3 Code cannot"
    );

    setup.linked_environments(true);
    // Any change wakes it, as does its periodic look.
    setup.max.set_display_name("Max again").unwrap();
    setup.link_code(1).await;
    setup.release_cli();
    eventually("failed", || {
        matches!(setup.agent_link().status, AgentLinkStatus::Failed { .. })
    })
    .await;
    assert_eq!(
        setup.agent_link().status,
        AgentLinkStatus::Failed {
            reason: "T3 Code could not link their environment.".into()
        },
        "a sentence for the user, not the CLI's"
    );
    let link = setup.agent_link();
    assert!(link.pairing.is_none() && link.token.is_none() && link.attempt.is_none());

    setup.max.set_display_name("Max once more").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(setup.cli_runs().len(), 1, "not retried at once");

    // Asked to, it tries again right away.
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    setup.link_code(2).await;
    setup.release_cli();
}

#[tokio::test]
async fn the_link_signs_in_as_t3_code_expects() {
    let setup = waiting_to_link().await;
    let code = setup.link_code(1).await;
    // Register: 201 with the six fields T3 Code's server decodes.
    let registered = setup
        .http
        .post(setup.link_url("/oauth/mcp/register"))
        .json(
            &json!({"client_name": "T3 Code · Max's Mac", "redirect_uris": [LINK_REDIRECT_URI],
            "software_id": "t3code-peer-link"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(registered.status(), 201);
    let registered: Value = registered.json().await.unwrap();
    let client_id = registered["client_id"].as_str().unwrap().to_owned();
    assert_eq!(
        registered,
        json!({"client_id": client_id, "client_name": "T3 Code · Max's Mac",
            "redirect_uris": [LINK_REDIRECT_URI], "grant_types": ["authorization_code"],
            "response_types": ["code"], "token_endpoint_auth_method": "none"})
    );
    let refused = setup
        .http
        .post(setup.link_url("/oauth/mcp/register"))
        .json(&json!({"redirect_uris": ["http://evil.example/cb"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    let refused: Value = refused.json().await.unwrap();
    assert_eq!(refused["error"], "invalid_redirect_uri");

    // Decisions refused for anything but a correct request leave the code unspent.
    let other_port = format!("http://localhost:{}/mcp", setup.port + 1);
    let loopback = setup.url("/mcp");
    for (code, changes) in [
        ("wrong", json!({})),
        (code.as_str(), json!({"resource": other_port})),
        (code.as_str(), json!({"resource": loopback})),
        (code.as_str(), json!({"resource": null})),
        (code.as_str(), json!({"client_id": "unknown"})),
        (
            code.as_str(),
            json!({"redirect_uri": "http://127.0.0.1/elsewhere"}),
        ),
        (code.as_str(), json!({"response_type": "token"})),
        (code.as_str(), json!({"code_challenge_method": "plain"})),
        (code.as_str(), json!({"code_challenge": "short"})),
    ] {
        let refused = setup.decide(&client_id, code, changes.clone()).await;
        assert_eq!(refused.status(), 400, "{changes}");
        let refused: Value = refused.json().await.unwrap();
        assert_eq!(refused["_tag"], "AuthMcpApprovalError", "{changes}");
        assert!(refused["message"].is_string());
    }
    let denied = setup
        .http
        .post(setup.link_url("/oauth/mcp/decision"))
        .json(&json!({"authorization": {}, "decision": {"_tag": "deny"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 400);

    // The code approves once.
    let authorization = setup.approve(&client_id, &code).await;
    assert_eq!(
        setup.decide(&client_id, &code, json!({})).await.status(),
        400,
        "used"
    );

    // The token: bound to client, redirect, resource and verifier; spent by its first use.
    let wrong = setup
        .token_for(&client_id, &authorization, &"x".repeat(43))
        .await;
    assert_eq!(wrong.status(), 400);
    let wrong: Value = wrong.json().await.unwrap();
    assert_eq!(wrong["error"], "invalid_grant");
    let spent = setup.token_for(&client_id, &authorization, VERIFIER).await;
    assert_eq!(spent.status(), 400, "a failed exchange spends the code");
    let unsupported = setup
        .exchange(&[("grant_type", "refresh_token"), ("refresh_token", "r")])
        .await;
    let unsupported: Value = unsupported.json().await.unwrap();
    assert_eq!(unsupported["error"], "unsupported_grant_type");
    let incomplete = setup
        .exchange(&[("grant_type", "authorization_code"), ("code", "c")])
        .await;
    let incomplete: Value = incomplete.json().await.unwrap();
    assert_eq!(incomplete["error"], "invalid_request");

    // A new attempt (asked for): the token request is bound to its decision.
    setup.release_cli();
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    let code = setup.link_code(2).await;
    let authorization = setup.approve(&client_id, &code).await;
    for (name, value) in [
        ("client_id", "other"),
        ("redirect_uri", "http://127.0.0.1/elsewhere"),
        ("resource", loopback.as_str()),
    ] {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", authorization.as_str()),
            ("redirect_uri", LINK_REDIRECT_URI),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
        ];
        form.retain(|(field, _)| *field != name);
        form.push((name, value));
        let refused = setup.exchange(&form).await;
        assert_eq!(refused.status(), 400, "{name}");
    }
    setup.release_cli();
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    let code = setup.link_code(3).await;
    let authorization = setup.approve(&client_id, &code).await;
    let token = setup.token_for(&client_id, &authorization, VERIFIER).await;
    assert_eq!(token.status(), 200);
    let token: Value = token.json().await.unwrap();
    assert_eq!(token["token_type"], "Bearer");
    assert_eq!(token["scope"], "orchestration:read", "what Pau grants");
    assert!(
        token["expires_in"].as_u64().unwrap() > 365 * 24 * 3600,
        "no refresh flow"
    );
    let access_token = token["access_token"].as_str().unwrap();
    let stored = setup.agent_link().token.unwrap();
    assert_ne!(stored.token_sha256, access_token, "only a hash is kept");
    setup.release_cli();
    eventually("linked", || {
        setup.agent_link().status == AgentLinkStatus::Linked
    })
    .await;
    setup.mcp_session(access_token).await;

    // An expired code is refused.
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    let code = setup.link_code(4).await;
    setup
        .max
        .store()
        .update(|state| {
            let friend = state.friends.get_mut(&setup.pau.id()).unwrap();
            friend.guest.agent_link.pairing.as_mut().unwrap().expires_at = chrono::Utc::now();
        })
        .unwrap();
    assert_eq!(
        setup.decide(&client_id, &code, json!({})).await.status(),
        400,
        "expired"
    );
}

/// An authorization code buys a token only while its attempt is the one in progress: once
/// that attempt failed, or the link is made, a late one buys nothing and replaces nothing.
#[tokio::test]
async fn a_sign_in_outliving_its_attempt_buys_nothing() {
    let setup = waiting_to_link().await;
    let client_id = setup.register().await;
    let code = setup.link_code(1).await;
    let late = setup.approve(&client_id, &code).await;
    setup.release_cli();
    eventually("the attempt failed", || {
        matches!(setup.agent_link().status, AgentLinkStatus::Failed { .. })
    })
    .await;
    let refused = setup.token_for(&client_id, &late, VERIFIER).await;
    assert_eq!(refused.status(), 400);
    let refused: Value = refused.json().await.unwrap();
    assert_eq!(refused["error"], "invalid_grant");
    assert!(setup.agent_link().token.is_none());

    // Nor does one from an attempt overtaken by a link that works.
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    let code = setup.link_code(2).await;
    let first = setup.approve(&client_id, &code).await;
    let working = setup.token_for(&client_id, &first, VERIFIER).await;
    let working: Value = working.json().await.unwrap();
    let working = working["access_token"].as_str().unwrap().to_owned();
    setup.release_cli();
    eventually("linked", || {
        setup.agent_link().status == AgentLinkStatus::Linked
    })
    .await;
    let refused = setup.token_for(&client_id, &late, VERIFIER).await;
    assert_eq!(refused.status(), 400);
    setup.mcp_session(&working).await;
}

#[tokio::test]
async fn the_descriptor_names_this_pairs_environment_only() {
    let setup = Setup::new().await;
    let descriptor: Value = setup.get(DESCRIPTOR, None).await.json().await.unwrap();
    assert_eq!(
        descriptor["environmentId"],
        environment_id(&setup.pau, &setup.max)
    );
    assert_eq!(
        descriptor["capabilities"],
        json!({"mcpModeLimitHeader": true, "linkFence": true}),
        "no route but /mcp is offered to the link"
    );

    setup.descriptor.lock().unwrap()["label"] = json!("x".repeat(10_000));
    let descriptor: Value = setup.get(DESCRIPTOR, None).await.json().await.unwrap();
    assert_eq!(descriptor["label"].as_str().unwrap().chars().count(), 100);

    // Answering as another environment (one of Max's other machines, say) gets nowhere.
    setup.descriptor.lock().unwrap()["environmentId"] = json!("coop-0123456789abcdef");
    assert_eq!(setup.get(DESCRIPTOR, None).await.status(), 502);
}

#[tokio::test]
async fn only_t3_codes_server_reaches_the_link_routes() {
    let (setup, client_token, link_token) = Setup::linked().await;
    let page = "https://evil.example";
    let register = json!({"redirect_uris": [LINK_REDIRECT_URI]});
    let from_page = setup
        .http
        .post(setup.link_url("/oauth/mcp/register"))
        .header("origin", page)
        .json(&register)
        .send()
        .await
        .unwrap();
    assert_eq!(from_page.status(), 403);
    let simple = setup
        .http
        .post(setup.link_url("/oauth/mcp/register"))
        .header("content-type", "text/plain")
        .body(register.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        simple.status(),
        415,
        "a body a page may post without asking"
    );
    for path in ["/oauth/mcp/register", "/mcp"] {
        let preflight = setup
            .http
            .request(reqwest::Method::OPTIONS, setup.link_url(path))
            .header("origin", page)
            .header("access-control-request-method", "POST")
            .send()
            .await
            .unwrap();
        assert_ne!(preflight.status(), 204, "{path}");
        assert!(
            !preflight
                .headers()
                .contains_key("access-control-allow-origin")
        );
    }
    let call = tool_call("t3_thread_read");
    let from_page = setup
        .http
        .post(setup.link_url("/mcp"))
        .bearer_auth(&link_token)
        .header("origin", page)
        .json(&call)
        .send()
        .await
        .unwrap();
    assert_eq!(from_page.status(), 403);
    let plain = setup
        .http
        .post(setup.link_url("/mcp"))
        .bearer_auth(&link_token)
        .header("content-type", "text/plain")
        .body(call.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 415);

    // The app's routes keep their CORS.
    let preflight = setup
        .http
        .request(reqwest::Method::OPTIONS, setup.url("/api/auth/session"))
        .header("origin", "t3code://app")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), 204);
    let session = setup
        .http
        .get(setup.url("/api/auth/session"))
        .bearer_auth(&client_token)
        .header("origin", "t3code://app")
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), 200);
    assert_eq!(session.headers()["access-control-allow-origin"], "*");
}

#[tokio::test]
async fn the_link_token_opens_mcp_and_nothing_else() {
    let (setup, client_token, link_token) = Setup::linked().await;

    // The link token opens no route of T3 Code's.
    assert_eq!(
        setup
            .get("/api/auth/session", Some(&link_token))
            .await
            .status(),
        401
    );
    assert_eq!(setup.get(DESCRIPTOR, Some(&link_token)).await.status(), 401);
    let ticket = setup
        .http
        .post(setup.url("/api/auth/websocket-ticket/rpc"))
        .bearer_auth(&link_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ticket.status(), 401);
    assert_eq!(setup.renew(&link_token).await.status(), 401);
    let mut socket =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
            setup.ws_url("/ws"),
        )
        .unwrap();
    socket.headers_mut().insert(
        "authorization",
        format!("Bearer {link_token}").parse().unwrap(),
    );
    assert!(refused_with(
        &tokio_tungstenite::connect_async(socket).await,
        401
    ));

    // Nothing but the link token opens /mcp.
    let call = tool_call("t3_thread_read");
    let media = setup.ticket(&client_token, "media").await;
    for (credential, path) in [
        (Some(client_token.as_str()), "/mcp".to_owned()),
        (Some("forged"), "/mcp".to_owned()),
        (None, "/mcp".to_owned()),
        (None, format!("/mcp?wsTicket={media}")),
    ] {
        let mut request = setup.http.post(setup.link_url(&path)).json(&call);
        if let Some(credential) = credential {
            request = request.bearer_auth(credential);
        }
        assert_eq!(
            request.send().await.unwrap().status(),
            401,
            "{credential:?} {path}"
        );
    }

    // A session first: without one, or with one this proxy never opened, 404.
    assert_eq!(setup.mcp(&link_token, None, &call).await.status(), 404);
    assert_eq!(
        setup.mcp(&link_token, Some("forged"), &call).await.status(),
        404
    );
    let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "t3code-peer", "version": "1"}}});
    let initialized = setup.mcp(&link_token, None, &initialize).await;
    assert_eq!(initialized.status(), 200);
    assert_eq!(initialized.headers()["mcp-protocol-version"], "2025-06-18");
    assert!(initialized.headers().contains_key("mcp-session-id"));
    let initialized: Value = initialized.json().await.unwrap();
    assert_eq!(initialized["id"], 0);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
    assert!(initialized["result"]["serverInfo"]["name"].is_string());
    let session = setup.mcp_session(&link_token).await;

    // A tool call crosses as it came, marked `link`, with the mode limit and nothing local.
    let crossed = setup
        .http
        .post(setup.link_url("/mcp?leak=1"))
        .bearer_auth(&link_token)
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("t3-mode-limit", "approval-required/default")
        .header("t3-sender-thread", "env/thread/title")
        .header("mcp-session-id", &session)
        .header("mcp-protocol-version", "2025-06-18")
        .header("x-coop-auth", "client")
        .body(call.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(crossed.status(), 200);
    let arrived: Value = crossed.json().await.unwrap();
    assert_eq!(arrived["method"], "POST");
    assert_eq!(arrived["pathAndQuery"], "/mcp");
    assert_eq!(arrived["body"], call.to_string(), "the request as received");
    let headers = arrived_headers(&arrived);
    assert_eq!(headers["x-coop-auth"], ["link"]);
    assert_eq!(headers["t3-mode-limit"], ["approval-required/default"]);
    assert_eq!(headers["accept"], ["application/json, text/event-stream"]);
    assert_eq!(headers["content-type"], ["application/json"]);
    for local in [
        "authorization",
        "mcp-session-id",
        "mcp-protocol-version",
        "t3-sender-thread",
        "host",
    ] {
        assert!(!headers.contains_key(local), "{local} reached the friend");
    }
    assert!(!arrived.to_string().contains(&link_token));

    // Nothing else crosses.
    let local = |message: Value| {
        let (link_token, session) = (&link_token, &session);
        let setup = &setup;
        async move { setup.mcp(link_token, Some(session), &message).await }
    };
    let listed = local(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
    assert_eq!(listed.status(), 200);
    let listed: Value = listed.json().await.unwrap();
    assert_eq!(listed["error"]["code"], -32601);
    assert_eq!(listed["id"], 2);
    let batch = local(json!([tool_call("t3_thread_read")])).await;
    assert_eq!(batch.status(), 400);
    let notified = local(json!({"jsonrpc": "2.0", "method": "notifications/cancelled"})).await;
    assert_eq!(notified.status(), 202);
    let get = setup
        .http
        .get(setup.link_url("/mcp"))
        .bearer_auth(&link_token)
        .header("mcp-session-id", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 405);
    // One byte over: the limit trips on the last byte, so the 413 can't race an unread body.
    let padded = |padding: usize| {
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "t3_thread_send", "arguments": {"message": "x".repeat(padding)}}})
    };
    let unpadded = serde_json::to_vec(&padded(0)).unwrap().len();
    let oversized = padded(MAX_MCP_REQUEST + 1 - unpadded);
    assert_eq!(local(oversized).await.status(), 413);

    // The friend's host decides nothing about the link or the session, and answers one JSON
    // body of bounded size, or nothing gets through.
    for status in [500, 503, 401, 403, 404, 200] {
        let answered = local(tool_call(&format!("status:{status}"))).await;
        assert_eq!(answered.status(), 502, "the host's {status} (as text)");
    }
    assert_eq!(local(tool_call("big")).await.status(), 502, "too large");
    let answered = local(tool_call("t3_thread_read")).await;
    assert_eq!(answered.headers()["content-type"], "application/json");

    // Removed in T3 Code: the token is revoked, and the link not made again unasked.
    assert_eq!(setup.revoke("unknown").await.status(), 200);
    assert_eq!(setup.revoke(&client_token).await.status(), 200);
    assert_eq!(
        setup
            .get("/api/auth/session", Some(&client_token))
            .await
            .status(),
        200
    );
    let revoked = setup.revoke(&link_token).await;
    assert_eq!(revoked.status(), 200);
    assert!(revoked.bytes().await.unwrap().is_empty());
    assert_eq!(local(tool_call("t3_thread_read")).await.status(), 401);
    let link = setup.agent_link();
    assert_eq!(link.status, AgentLinkStatus::RemovedByUser);
    assert!(link.token.is_none() && !link.held);
    setup.max.set_display_name("Max again").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(setup.cli_runs().len(), 1, "not linked again unasked");
    setup.max.relink_agents(&setup.pau.id()).unwrap();
    setup.link_code(2).await;
}

#[tokio::test]
async fn an_unreachable_friend_is_no_revoked_link() {
    let (setup, _token, link_token) = Setup::linked().await;
    let session = setup.mcp_session(&link_token).await;
    setup.pau.shutdown().await;
    eventually("Max sees Pau offline", || {
        !setup.max.friend(&setup.pau.id()).unwrap().online
    })
    .await;
    let call = setup
        .mcp(&link_token, Some(&session), &tool_call("t3_thread_read"))
        .await;
    assert_eq!(call.status(), 503);
}

/// Max hides Pau. The proxy answers T3 Code itself with an empty environment under Pau's id, so
/// hiding takes effect even while Pau is offline or on an older app; agents' calls are refused.
#[tokio::test]
async fn while_hidden_the_proxy_answers_with_an_empty_environment() {
    let (setup, client_token, link_token) = Setup::linked().await;
    let mcp = setup.mcp_session(&link_token).await;
    let call = tool_call("t3_thread_read");
    let id = setup
        .get("/.well-known/t3/environment", None)
        .await
        .json::<Value>()
        .await
        .unwrap()["environmentId"]
        .clone();

    setup.max.set_hidden(&setup.pau.id(), true).unwrap();
    eventually("Pau is told", || {
        setup.pau.friend(&setup.max.id()).unwrap().hidden_by_peer
    })
    .await;
    let descriptor: Value = setup
        .get("/.well-known/t3/environment", None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(descriptor["environmentId"], id, "the same environment");
    let session = setup.get("/api/auth/session", Some(&client_token)).await;
    assert_eq!(session.status(), 200);
    let shell: Value = setup
        .get("/api/orchestration/shell", Some(&client_token))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(shell["projects"], serde_json::json!([]), "nothing to show");
    assert_eq!(
        setup.mcp(&link_token, Some(&mcp), &call).await.status(),
        503,
        "agents' calls are refused, the link kept"
    );
}
