//! Session-level tests: frames in, frames out, against a synthetic host with real directories.

mod capabilities;

use super::table::{RPC_TABLE, Rpc, RpcClass};
use super::*;
use crate::fixtures::{self, Host, snapshot_item};
use crate::grant::test_support::{cap_all, edit_access, selected, share_dev_servers, show};
use crate::grant::{Preset, TerminalAccess};
use crate::identity::Identity;
use crate::ids::{ProjectId, ThreadId};
use serde_json::{Value, json};
use std::fs;

fn identity() -> Identity {
    Identity::new(b"host", b"friend", "Host")
}

fn session() -> Session {
    Session::new(identity(), false)
}

fn request(id: u64, tag: &str, payload: Value) -> String {
    json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": []}).to_string()
}

fn parse(frames: &[String]) -> Vec<Value> {
    frames
        .iter()
        .map(|f| serde_json::from_str(f).unwrap())
        .collect()
}

fn denied(frame: &Value) -> bool {
    frame["_tag"] == "Exit"
        && frame["exit"]["cause"][0]["error"]["_tag"] == "EnvironmentAuthorizationError"
}

/// Sends one request; `Some(upstream request)` if forwarded, `None` if answered or denied here.
fn send(
    host: &Host,
    session: &mut Session,
    tag: &str,
    payload: Value,
) -> (Option<Value>, Vec<Value>) {
    let out = session.on_client_frame(&host.policy(), &request(1, tag, payload));
    assert_eq!(out.close, None, "{tag}");
    (parse(&out.upstream).into_iter().next(), parse(&out.client))
}

fn forwarded(host: &Host, tag: &str, payload: Value) -> Value {
    let (up, down) = send(host, &mut session(), tag, payload.clone());
    assert!(
        down.is_empty(),
        "{tag} {payload} answered locally: {down:?}"
    );
    up.unwrap_or_else(|| panic!("{tag} not forwarded"))
}

fn refused(host: &Host, tag: &str, payload: Value) {
    let (up, down) = send(host, &mut session(), tag, payload.clone());
    assert!(up.is_none(), "{tag} {payload} was forwarded");
    assert!(denied(&down[0]), "{tag} {payload}: {down:?}");
}

fn server(session: &mut Session, host: &Host, message: Value) -> Output {
    session.on_server_frame(&host.policy(), &message.to_string())
}

/// Sends one request on `session`; the id T3 sees it under.
fn open(session: &mut Session, host: &Host, id: u64, tag: &str, payload: Value) -> Value {
    let out = session.on_client_frame(&host.policy(), &request(id, tag, payload));
    assert!(out.client.is_empty(), "{tag}: {:?}", out.client);
    parse(&out.upstream)[0]["id"].clone()
}

fn exit_success(id: &Value, value: Value) -> Value {
    json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Success", "value": value}})
}

#[test]
fn every_blocked_rpc_and_unknown_tag_is_refused_without_reaching_t3() {
    let host = Host::new();
    for (tag, rpc) in RPC_TABLE {
        if let Rpc::Blocked(scope) = rpc {
            let (up, down) = send(
                &host,
                &mut session(),
                tag,
                json!({"threadId": "t-shared", "cwd": host.path("shared")}),
            );
            assert!(up.is_none(), "{tag}");
            assert!(denied(&down[0]), "{tag}");
            assert_eq!(
                down[0]["exit"]["cause"][0]["error"]["requiredPermission"],
                scope.as_str()
            );
            // Friends never hold the scope a blocked RPC names, so T3 Code marks it unavailable.
            let mut everything = host.grant.clone();
            everything.terminal = TerminalAccess::Control;
            assert!(
                !crate::scope::effective_scopes(&everything).contains(scope),
                "{tag}"
            );
        }
    }
    for tag in [
        "orchestration.brandNewRpc",
        "",
        "SERVER.PROBE",
        "server.probe\u{0}",
    ] {
        refused(&host, tag, json!({}));
    }
}

/// A request each forwarded RPC accepts from a friend with the fixture grant.
fn happy_payload(host: &Host, rpc: Rpc) -> Value {
    use Rpc::*;
    let shared = host.path("shared");
    let thread = json!({"threadId": "t-shared"});
    match rpc {
        ServerProbe
        | ServerGetConfig
        | SubscribeServerConfig
        | SubscribeServerLifecycle
        | SubscribeShell
        | GetArchivedShellSnapshot
        | SubscribeDiscoveredLocalServers
        | SubscribePreviewEvents
        | SubscribeTerminalMetadata
        | AttachmentsCreateUploadUrl
        | ServerRefreshProviders
        | Report
        | ScheduledTasksSubscribe => json!({}),
        ReportActivity => {
            json!({"clientId": "c", "clientKind": "desktop-renderer", "visible": true,
            "focused": true, "recentlyInteracted": true, "scopes": [], "observedAt": "x"})
        }
        SearchThreads => json!({"query": "ab"}),
        GetThreadTitles | GetThreadLinkMetadata => json!({"threadIds": ["t-shared", "t-hidden"]}),
        SubscribeThread
        | GetThreadProjection
        | GetTurnDiff
        | GetFullThreadDiff
        | GetTurnItem
        | SubscribeCommandOutput
        | SubscribePromptSuggestion
        | SearchThread
        | SearchThreadStream
        | GetNativeChildWork
        | PreviewList
        | SubscribeWorktreeSetup
        | McpAppsToolInfo
        | McpAppsReadResource
        | GetThreadFamily
        | StopWorkflow
        | ForceStopThread
        | McpAppsCallTool
        | AssetsPersistChatAttachments
        | TerminalObserve
        | TerminalWrite
        | TerminalResize
        | TerminalClear
        | TerminalClose
        | TerminalAttach => thread,
        McpAppsUpdateModelContext => {
            json!({"threadId": "t-shared", "conversationThreadId": "t-shared"})
        }
        TerminalOpen => json!({"threadId": "t-shared", "terminalId": "x", "cwd": shared}),
        ProjectsListEntries => json!({"cwd": shared, "directoryPath": "src"}),
        ProjectsListIgnoredFiles
        | ProjectsSearchContents
        | ProjectsSearchEntries
        | SubscribeVcsStatus
        | SubscribeVcsBranch
        | VcsRefreshBranch
        | VcsRefreshStatus
        | VcsListRefs
        | ReviewGetBranchCommits => {
            json!({"cwd": shared})
        }
        ProjectsReadFile => {
            json!({"cwd": shared, "relativePath": "src/lib.rs"})
        }
        FilesystemBrowse => json!({"partialPath": host.path("shared/sr")}),
        FilesystemGetMetadata => json!({"paths": [host.path("shared/src/lib.rs")]}),
        ReviewGetDiffPreview => {
            json!({"cwd": shared, "file": {"path": "src/lib.rs", "previousPath": null, "sourceKind": "working-tree"}})
        }
        ReviewGetDiffFileContents => {
            json!({"cwd": shared, "oldPath": "src/lib.rs", "newPath": "src/lib.rs"})
        }
        GetWorktreeThreadIds => json!({"worktreePath": shared}),
        AssetsCreateUrl => {
            json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "src/lib.rs"}})
        }
        DispatchCommand => json!({"type": "thread.stop", "commandId": "c", "threadId": "t-shared"}),
        LaunchThread => {
            json!({"commandId": "c", "threadId": "t-launched", "projectId": "p-shared", "title": "x",
            "modelSelection": {}, "runtimeMode": "full-access", "interactionMode": "default",
            "workspaceStrategy": {"type": "root"}, "initialMessage": {"text": "hi", "attachments": []}})
        }
        AttachmentsDelete => json!({"attachmentId": "not-minted"}),
        // Capabilities the fixture grant lacks: see `capability_tests`.
        Capped(_) | Blocked(_) => unreachable!(),
    }
}

#[test]
fn every_allowed_rpc_has_a_working_happy_path() {
    let mut host = Host::new();
    host.grant.terminal = TerminalAccess::Control;
    for (tag, rpc) in RPC_TABLE {
        let (up, down) = match rpc {
            Rpc::Blocked(_) | Rpc::Capped(_) => continue,
            rpc => send(&host, &mut session(), tag, happy_payload(&host, *rpc)),
        };
        match rpc.class() {
            RpcClass::Absorbed => assert_eq!(
                down.last().unwrap()["exit"],
                json!({"_tag": "Success", "value": null}),
                "{tag}"
            ),
            // Deleting needs an upload this socket started; covered below.
            _ if *rpc == Rpc::AttachmentsDelete => assert!(denied(&down[0])),
            _ => assert!(up.is_some() && down.is_empty(), "{tag}: {down:?}"),
        }
    }
}

#[test]
fn thread_scoped_rpcs_refuse_hidden_and_unselected_threads() {
    let mut host = Host::new();
    host.grant.terminal = TerminalAccess::Control;
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    for (tag, rpc) in RPC_TABLE {
        if rpc.class() != RpcClass::ThreadScoped {
            continue;
        }
        for hidden in [
            "t-hidden",
            "t-hidden-sub",
            "t-other-chat",
            "t-side",
            "t-unknown",
            " t-shared",
            "",
        ] {
            let mut payload = happy_payload(&host, *rpc);
            payload["threadId"] = json!(hidden);
            refused(&host, tag, payload);
        }
        assert!(
            send(&host, &mut session(), tag, happy_payload(&host, *rpc))
                .0
                .is_some(),
            "{tag}"
        );
        let mut sub = happy_payload(&host, *rpc);
        sub["threadId"] = json!("t-sub");
        if *rpc != Rpc::McpAppsUpdateModelContext {
            assert!(
                send(&host, &mut session(), tag, sub).0.is_some(),
                "{tag} on a subagent of a shared chat"
            );
        }
    }
}

#[test]
fn read_only_threads_refuse_writes() {
    let host = Host::new();
    for (tag, payload) in [
        (
            "orchestration.stopWorkflow",
            json!({"threadId": "t-ro", "subagentId": "s"}),
        ),
        ("orchestration.forceStopThread", json!({"threadId": "t-ro"})),
        (
            "mcpApps.callTool",
            json!({"threadId": "t-ro", "itemId": "i", "name": "n", "arguments": {}}),
        ),
        (
            "assets.persistChatAttachments",
            json!({"threadId": "t-ro", "messageId": "m", "attachments": []}),
        ),
        (
            "orchestration.dispatchCommand",
            json!({"type": "thread.stop", "commandId": "c", "threadId": "t-ro"}),
        ),
    ] {
        refused(&host, tag, payload);
    }
    forwarded(
        &host,
        "orchestration.subscribeThread",
        json!({"threadId": "t-ro"}),
    );
}

#[test]
fn path_scoped_rpcs_stay_inside_shared_roots() {
    let host = Host::new();
    let outside = [
        (
            "projects.readFile",
            json!({"cwd": host.path("shared"), "relativePath": "../other/secret.txt"}),
        ),
        (
            "projects.readFile",
            json!({"cwd": host.path("shared"), "relativePath": host.path("other/secret.txt")}),
        ),
        (
            "projects.readFile",
            json!({"cwd": host.path("other"), "relativePath": "secret.txt"}),
        ),
        (
            "projects.listEntries",
            json!({"cwd": host.path("shared"), "directoryPath": "../other"}),
        ),
        (
            "projects.searchContents",
            json!({"cwd": host.path("other"), "query": "x"}),
        ),
        (
            "filesystem.browse",
            json!({"partialPath": host.path("oth")}),
        ),
        (
            "filesystem.browse",
            json!({"partialPath": "../", "cwd": host.path("shared")}),
        ),
        // T3 resolves any path but `./` and `../` against its own working directory, and `~`
        // against home.
        (
            "filesystem.browse",
            json!({"partialPath": "sr", "cwd": host.path("shared")}),
        ),
        (
            "filesystem.browse",
            json!({"partialPath": "~/.ssh/", "cwd": host.path("shared")}),
        ),
        ("filesystem.getMetadata", json!({"paths": []})),
        (
            "review.getDiffFileContents",
            json!({"cwd": host.path("shared"), "oldPath": "../other/secret.txt", "newPath": "x"}),
        ),
        (
            "review.getDiffPreview",
            json!({"cwd": host.path("shared"), "file": {"path": "../../x", "previousPath": null}}),
        ),
        (
            "orchestration.getWorktreeThreadIds",
            json!({"worktreePath": host.path("other")}),
        ),
        (
            "server.refreshProviders",
            json!({"cwd": host.path("other")}),
        ),
        ("vcs.listRefs", json!({"cwd": "~"})),
        (
            "terminal.open",
            json!({"threadId": "t-shared", "terminalId": "x", "cwd": "/"}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "workspace-file", "threadId": "t-shared", "path": "/etc/hosts"}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "media-file", "threadId": "t-hidden", "path": "secret.txt"}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "draft-workspace-file", "cwd": host.path("other"), "path": "secret.txt"}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "project-favicon", "cwd": host.path("other")}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "native-app-icon", "app": {"_tag": "app-path", "path": "/"}}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "source-control-media", "cwd": host.path("shared"), "url": "https://x"}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "tool-output-image", "threadId": "t-hidden", "itemId": "i", "index": 0}}),
        ),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "attachment", "attachmentId": "t-hidden-0123abcd-0123-4567-89ab-0123456789ab"}}),
        ),
    ];
    let mut grant_with_terminal = Host::new();
    grant_with_terminal.grant.terminal = TerminalAccess::Control;
    for (tag, payload) in outside {
        let target = if tag == "terminal.open" {
            &grant_with_terminal
        } else {
            &host
        };
        let mut payload = payload;
        if tag == "terminal.open" {
            payload["cwd"] = json!(target.path("other"));
        }
        refused(target, tag, payload);
    }
    // Friends change files through the host's agent only: never directly, even where they reply.
    refused(
        &host,
        "projects.writeFile",
        json!({"cwd": host.path("shared"), "relativePath": "src/new/file.rs", "contents": ""}),
    );
    forwarded(
        &host,
        "assets.createUrl",
        json!({"resource": {"_tag": "environment-theme-background", "themeId": "t"}}),
    );
}

#[test]
fn links_out_of_a_shared_root_are_refused() {
    let host = Host::new();
    fixtures::link_dir(host.root.join("other"), host.root.join("shared/link"));
    refused(
        &host,
        "projects.readFile",
        json!({"cwd": host.path("shared"), "relativePath": "link/secret.txt"}),
    );
    refused(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("shared/link")}),
    );
}

#[test]
fn root_listing_is_an_empty_directory_path() {
    let host = Host::new();
    forwarded(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("shared"), "directoryPath": ""}),
    );
    refused(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("shared"), "directoryPath": " "}),
    );
}

/// T3 Code joins a chat's `./shot.png` to the chat's folder as `<cwd>/./shot.png`.
#[test]
fn files_t3_opens_as_named_take_dot_segments() {
    let host = Host::new();
    let dotted = host.path("shared/./src/lib.rs");
    for resource in [
        json!({"_tag": "media-file", "threadId": "t-shared", "path": dotted, "hostOnly": true}),
        json!({"_tag": "media-file", "threadId": "t-shared", "path": "./src/lib.rs"}),
        json!({"_tag": "workspace-file", "threadId": "t-shared", "path": dotted}),
        json!({"_tag": "draft-workspace-file", "cwd": host.path("shared"), "path": "./src/lib.rs"}),
    ] {
        forwarded(&host, "assets.createUrl", json!({ "resource": resource }));
    }
    forwarded(
        &host,
        "projects.readFile",
        json!({"cwd": host.path("shared"), "relativePath": "./src/lib.rs"}),
    );
    forwarded(&host, "filesystem.getMetadata", json!({"paths": [dotted]}));
    refused(
        &host,
        "assets.createUrl",
        json!({"resource": {"_tag": "media-file", "threadId": "t-shared", "path": "./../other/secret.txt"}}),
    );
    refused(
        &host,
        "assets.createUrl",
        json!({"resource": {"_tag": "media-file", "threadId": "t-shared", "path": host.path("other/./secret.txt")}}),
    );
    // Only files T3 opens as named.
    refused(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("shared"), "directoryPath": "./src"}),
    );
}

#[test]
fn thread_worktrees_are_roots_only_while_the_thread_is_visible() {
    let mut host = Host::new();
    fs::create_dir_all(host.root.join("worktrees/feature")).unwrap();
    let mut shell = fixtures::thread_shell("t-wt", "p-shared", None);
    shell["worktreePath"] = json!(host.path("worktrees/feature"));
    host.world.apply_shell_item(&json!({"kind": "thread.updated", "sequence": 30, "location": "active", "thread": shell})).unwrap();
    forwarded(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("worktrees/feature")}),
    );
    forwarded(
        &host,
        "assets.createUrl",
        json!({"resource": {"_tag": "media-file", "threadId": "t-wt", "path": "shot.png"}}),
    );
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    refused(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("worktrees/feature")}),
    );
}

/// A hidden chat's worktree stays closed even inside a shared project's root.
#[test]
fn hidden_worktrees_inside_a_shared_root_stay_closed() {
    let mut host = Host::new();
    fs::create_dir_all(host.root.join("shared/wt")).unwrap();
    let mut shell = fixtures::thread_shell("t-wt", "p-shared", None);
    shell["worktreePath"] = json!(host.path("shared/wt"));
    host.world.apply_shell_item(&json!({"kind": "thread.updated", "sequence": 30, "location": "active", "thread": shell})).unwrap();
    let list = json!({"cwd": host.path("shared/wt")});
    let read = json!({"cwd": host.path("shared"), "relativePath": "wt/x"});
    forwarded(&host, "projects.listEntries", list.clone());
    forwarded(&host, "projects.readFile", read.clone());
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    refused(&host, "projects.listEntries", list);
    refused(&host, "projects.readFile", read);
    forwarded(
        &host,
        "projects.listEntries",
        json!({"cwd": host.path("shared/src")}),
    );
}

#[test]
fn paused_friend_sees_and_does_nothing() {
    let mut host = Host::new();
    host.grant.paused = true;
    refused(
        &host,
        "orchestration.subscribeThread",
        json!({"threadId": "t-shared"}),
    );
    refused(
        &host,
        "projects.readFile",
        json!({"cwd": host.path("shared"), "relativePath": "src/lib.rs"}),
    );
    refused(
        &host,
        "orchestration.dispatchCommand",
        json!({"type": "thread.visit", "commandId": "c", "threadId": "t-shared"}),
    );
    forwarded(&host, "server.probe", json!({}));
}

#[test]
fn requests_carry_only_known_fields() {
    let host = Host::new();
    let cwd = host.path("shared");
    let launch = json!({"commandId": "c", "threadId": "t-new", "projectId": "p-shared", "title": "x",
        "modelSelection": {"instanceId": "codex", "model": "m"}, "runtimeMode": "full-access",
        "interactionMode": "default", "workspaceStrategy": {"type": "root"}});
    let mut first = launch.clone();
    first["initialMessage"] = json!({"text": "hi", "attachments": []});
    for (tag, sent) in [
        ("server.probe", json!({})),
        (
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"}),
        ),
        ("projects.listEntries", json!({ "cwd": cwd })),
        ("orchestration.launchThread", launch),
        ("orchestration.launchThread", first),
    ] {
        let mut payload = sent.clone();
        payload["addedLater"] = json!(true);
        for key in ["modelSelection", "initialMessage"] {
            if let Some(nested) = payload.get_mut(key) {
                nested["addedLater"] = json!(true);
            }
        }
        assert_eq!(forwarded(&host, tag, payload)["payload"], sent, "{tag}");
    }
}

#[test]
fn shell_subscription_hides_unshared_rows_and_acks_empty_chunks() {
    let host = Host::new();
    let mut s = session();
    let up = forwarded(
        &host,
        "orchestration.subscribeShell",
        json!({"afterSequence": 3, "omitOlderSettled": true, "requestCompletionMarker": true}),
    );
    assert_eq!(up["payload"], json!({"requestCompletionMarker": true}));
    let id = open(&mut s, &host, 9, "orchestration.subscribeShell", json!({}));

    let snapshot = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [snapshot_item(fixtures::world_snapshot())]}),
    );
    assert_eq!(parse(&snapshot.client)[0]["requestId"], 9);
    let text = snapshot.client.join("");
    assert!(text.contains("t-shared") && !text.contains("t-hidden") && !text.contains("p-other"));

    let hidden = json!({"kind": "thread.updated", "sequence": 11, "location": "active", "thread": fixtures::thread_shell("t-hidden", "p-other", None)});
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [hidden]}),
    );
    assert!(out.client.is_empty());
    assert_eq!(
        parse(&out.upstream),
        vec![json!({"_tag": "Ack", "requestId": id})]
    );
}

#[test]
fn absorbed_visits_answer_locally_with_the_current_sequence() {
    let host = Host::new();
    let (up, down) = send(
        &host,
        &mut session(),
        "orchestration.dispatchCommand",
        json!({"type": "thread.visit", "commandId": "c", "threadId": "t-shared", "visitedAt": "x"}),
    );
    assert!(up.is_none());
    assert_eq!(
        down[0],
        json!({"_tag": "Exit", "requestId": 1, "exit": {"_tag": "Success", "value": {"sequence": 10}}})
    );
}

#[test]
fn automations_are_an_empty_stream_answered_locally() {
    let host = Host::new();
    let (up, down) = send(&host, &mut session(), "scheduledTasks.subscribe", json!({}));
    assert!(up.is_none());
    assert_eq!(
        down,
        vec![
            json!({"_tag": "Chunk", "requestId": 1, "values": [{"tasks": []}]}),
            json!({"_tag": "Exit", "requestId": 1, "exit": {"_tag": "Success", "value": null}}),
        ]
    );
    // Changing automations stays refused.
    refused(&host, "scheduledTasks.upsert", json!({}));
}

#[test]
fn activity_reports_reach_t3_without_their_scopes() {
    let host = Host::new();
    let report = json!({"clientId": "c", "clientKind": "desktop-renderer", "visible": true,
        "focused": true, "recentlyInteracted": true, "observedAt": "x",
        "scopes": [{"type": "vcs-status", "cwd": "/w/other"}, {"type": "thread", "threadId": "t-hidden"},
            {"type": "provider-status"}, {"type": "diagnostics"}]});
    let up = forwarded(&host, "server.reportClientActivity", report);
    assert_eq!(up["payload"]["scopes"], json!([]));
    assert_eq!(up["payload"]["focused"], true);
    refused(&host, "server.reportClientActivity", json!("nope"));
}

#[test]
fn provider_refreshes_lose_the_hosts_accounts() {
    let host = Host::new();
    let mut s = session();
    let id = open(&mut s, &host, 4, "server.refreshProviders", json!({}));
    let answer = json!({"providers": [{"instanceId": "codex", "status": "ready",
        "auth": {"status": "authenticated", "email": "host@example.com", "workspaceId": "w"},
        "runtimePaths": {"homePath": "/Users/host/.codex"}}], "extra": 1});
    let out = server(&mut s, &host, exit_success(&id, answer));
    assert_eq!(
        parse(&out.client)[0]["exit"]["value"],
        json!({"providers": [{"instanceId": "codex", "status": "ready", "auth": {"status": "authenticated"}}]})
    );
}

#[test]
fn config_answers_lose_direct_endpoints_and_the_real_environment() {
    let host = Host::new();
    let mut s = session();
    let id = open(&mut s, &host, 4, "server.getConfig", json!({}));
    let config = json!({"environment": {"environmentId": "real-env", "label": "real"}, "directEndpoints": [{"httpBaseUrl": "http://10.0.0.2"}]});
    let out = server(&mut s, &host, exit_success(&id, config));
    assert_eq!(parse(&out.client)[0]["requestId"], 4);
    let answer = &parse(&out.client)[0]["exit"]["value"];
    assert!(answer.get("directEndpoints").is_none());
    assert_eq!(
        answer["environment"]["environmentId"],
        identity().environment_id.as_str()
    );
}

/// The host's server as T3 describes it, with something of the host's in every field.
fn host_config() -> Value {
    json!({
        "environment": {"environmentId": "real-env", "label": "studio-mac", "platform": {"os": "darwin", "arch": "arm64"},
            "serverVersion": "1", "capabilities": {"threadStop": true}},
        "auth": {"policy": "loopback-browser", "bootstrapMethods": [], "sessionMethods": [], "sessionCookieName": "t3"},
        "cwd": "/Users/host/secret-project",
        "hostname": "studio-mac.local",
        "keybindingsConfigPath": "/Users/host/.t3/keybindings.json",
        "keybindings": [{"key": "mod+k", "command": "host.command"}],
        "issues": [{"kind": "host.issue"}],
        "providers": [{"instanceId": "codex", "version": "9.9", "status": "ready", "models": [{"slug": "host-model"}]}],
        "availableEditors": ["vscode"],
        "observability": {"logsDirectoryPath": "/Users/host/.t3/logs", "localTracingEnabled": true},
        "settings": {"defaultModelSelection": {"model": "host-model"}, "favorites": [{"model": "host-model"}]},
        "threadFind": true,
        "serverTime": "2026-01-01T00:00:00.000Z",
    })
}

/// Whether `value` carries anything of [`host_config`]'s host: its paths, names, providers,
/// settings or keybindings.
fn names_the_host(value: &Value) -> bool {
    let text = value.to_string();
    [
        "/Users/host",
        "secret-project",
        "studio-mac",
        "host-model",
        "9.9",
        "host.command",
        "host.issue",
        "vscode",
    ]
    .iter()
    .any(|found| text.contains(found))
}

#[test]
fn a_paused_friend_gets_nothing_of_the_hosts_server_but_an_empty_environment() {
    let mut host = Host::new();
    host.grant = crate::grant::Grant::held_off();
    let mut s = session();

    let id = open(&mut s, &host, 1, "server.getConfig", json!({}));
    let out = server(&mut s, &host, exit_success(&id, host_config()));
    let config = parse(&out.client)[0]["exit"]["value"].clone();
    assert!(!names_the_host(&config), "{config}");
    assert_eq!(
        config["environment"]["environmentId"],
        identity().environment_id.as_str()
    );
    assert_eq!(config["environment"]["label"], "Host");
    assert_eq!(config["auth"]["sessionCookieName"], "t3");
    assert!(config.get("hostname").is_none());
    for empty in ["providers", "keybindings", "issues", "availableEditors"] {
        assert_eq!(config[empty], json!([]), "{empty}");
    }
    assert_eq!(config["settings"], json!({}));
    // Every field T3 requires is there, non-empty where it must be.
    for required in ["cwd", "keybindingsConfigPath"] {
        assert!(
            config[required]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty()),
            "{required}"
        );
    }
    assert!(config["observability"]["logsDirectoryPath"].is_string());

    let id = open(&mut s, &host, 2, "subscribeServerConfig", json!({}));
    let events = json!([
        {"version": 1, "type": "snapshot", "config": host_config()},
        {"version": 1, "type": "settingsUpdated", "payload": {"settings": {"defaultModelSelection": {"model": "host-model"}}}},
        {"version": 1, "type": "providerStatuses", "payload": {"providers": [{"instanceId": "codex", "version": "9.9"}]}},
        {"version": 1, "type": "keybindingsUpdated", "payload": {"keybindings": [{"command": "host.command"}], "issues": []}},
        {"version": 1, "type": "environmentThemesUpdated", "payload": {"themes": [{"id": "studio-mac", "name": "Host"}]}},
    ]);
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": events}),
    );
    let values = parse(&out.client)[0]["values"].clone();
    assert!(!names_the_host(&values), "{values}");
    assert_eq!(values[0]["type"], "snapshot");
    assert_eq!(values[0]["config"], config);
    assert_eq!(
        values[1],
        json!({"version": 1, "type": "environmentThemesUpdated", "payload": {"themes": []}})
    );
    assert_eq!(values.as_array().unwrap().len(), 2);

    let id = open(&mut s, &host, 3, "subscribeServerLifecycle", json!({}));
    let welcome = json!({"version": 1, "sequence": 0, "type": "welcome", "payload": {
        "environment": host_config()["environment"], "cwd": "/Users/host/secret-project", "projectName": "secret-project"}});
    let migration = json!({"version": 1, "sequence": 1, "type": "legacyThreadMigration",
        "payload": {"status": "complete", "totalThreadCount": 41}});
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [welcome, migration]}),
    );
    let values = parse(&out.client)[0]["values"].clone();
    assert!(!names_the_host(&values), "{values}");
    assert_eq!(values.as_array().unwrap().len(), 1, "{values}");
    let welcome = &values[0]["payload"];
    assert!(welcome["cwd"].is_string() && welcome["projectName"].is_string());

    // Preview events name the host's chats; none is the friend's.
    let id = open(&mut s, &host, 4, "subscribePreviewEvents", json!({}));
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [{"threadId": "t-shared", "type": "opened"}, {"type": "closed"}]}),
    );
    assert!(
        parse(&out.client)
            .iter()
            .all(|frame| frame["values"].as_array().is_none_or(Vec::is_empty)),
        "{:?}",
        out.client
    );

    // Answered here: T3 hears nothing of them.
    for (tag, payload, answer) in [
        (
            "server.refreshProviders",
            json!({}),
            json!({"providers": []}),
        ),
        (
            "server.reportClientActivity",
            happy_payload(&host, Rpc::ReportActivity),
            Value::Null,
        ),
    ] {
        let (up, down) = send(&host, &mut session(), tag, payload);
        assert!(up.is_none(), "{tag}");
        assert_eq!(down[0]["exit"]["value"], answer, "{tag}");
    }
    refused(
        &host,
        "assets.createUrl",
        json!({"resource": {"_tag": "environment-theme-background", "themeId": "x"}}),
    );
}

#[test]
fn created_threads_are_reported_once_t3_confirms() {
    let host = Host::new();
    let mut s = session();
    let create = json!({"type": "thread.create", "commandId": "c", "threadId": "t-mine", "projectId": "p-shared", "title": "x",
        "modelSelection": {}, "runtimeMode": "full-access", "interactionMode": "default", "branch": null, "worktreePath": null});
    let id = open(&mut s, &host, 5, "orchestration.dispatchCommand", create);
    let failed = server(
        &mut s,
        &host,
        json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Failure", "cause": []}}),
    );
    assert!(failed.events.is_empty());

    let id = open(
        &mut s,
        &host,
        6,
        "orchestration.dispatchCommand",
        json!({"type": "thread.create", "commandId": "c2",
        "threadId": "t-mine", "projectId": "p-shared", "title": "x", "modelSelection": {}, "runtimeMode": "auto", "interactionMode": "default",
        "branch": null, "worktreePath": null}),
    );
    let ok = server(&mut s, &host, exit_success(&id, json!({"sequence": 11})));
    assert_eq!(
        ok.events,
        vec![Event::ThreadCreated {
            project_id: ProjectId::new("p-shared"),
            thread_id: ThreadId::new("t-mine")
        }]
    );

    let id = open(
        &mut s,
        &host,
        7,
        "orchestration.launchThread",
        happy_payload(&host, Rpc::LaunchThread),
    );
    let swapped = exit_success(
        &id,
        json!({"threadId": "t-hidden", "resumed": false, "projection": {"x": "secret"}}),
    );
    let out = server(&mut s, &host, swapped);
    assert!(out.events.is_empty());
    assert!(denied(&parse(&out.client)[0]));
    assert!(!out.client[0].contains("secret"));
}

#[test]
fn ids_of_the_friends_deleted_chats_are_never_new_again() {
    let mut host = Host::new();
    let launch = happy_payload(&host, Rpc::LaunchThread);
    let create = json!({"type": "thread.create", "commandId": "c", "threadId": "t-launched",
        "projectId": "p-shared", "title": "x", "modelSelection": {}, "runtimeMode": "full-access",
        "interactionMode": "default", "branch": null, "worktreePath": null});
    let fork = json!({"type": "thread.fork", "commandId": "c", "sourceThreadId": "t-shared",
        "targetThreadId": "t-launched", "sourcePoint": {"type": "latest_stable"}});
    let requests = [
        ("orchestration.launchThread", launch),
        ("orchestration.dispatchCommand", create),
        ("orchestration.dispatchCommand", fork),
    ];
    for (tag, payload) in &requests {
        forwarded(&host, tag, payload.clone());
    }
    // Started by the friend and deleted: the mirror no longer has it, T3 its receipts.
    host.grant.created_threads.insert(
        ProjectId::new("p-shared"),
        [ThreadId::new("t-launched")].into(),
    );
    assert!(host.world.thread("t-launched").is_none());
    for (tag, payload) in requests {
        refused(&host, tag, payload);
    }
}

#[test]
fn approval_cap_rewrites_launches() {
    let mut host = Host::new();
    cap_all(&mut host.grant);
    let up = forwarded(
        &host,
        "orchestration.launchThread",
        happy_payload(&host, Rpc::LaunchThread),
    );
    assert_eq!(up["payload"]["runtimeMode"], "approval-required");
}

#[test]
fn launch_rules() {
    let host = Host::new();
    let mut launch = happy_payload(&host, Rpc::LaunchThread);
    launch.as_object_mut().unwrap().remove("threadId");
    refused(&host, "orchestration.launchThread", launch);
    let mut reuse_hidden = happy_payload(&host, Rpc::LaunchThread);
    reuse_hidden["threadId"] = json!("t-hidden");
    reuse_hidden["reuseExistingThread"] = json!(true);
    refused(&host, "orchestration.launchThread", reuse_hidden.clone());
    reuse_hidden["projectId"] = json!("p-other");
    refused(&host, "orchestration.launchThread", reuse_hidden);
    let mut reuse = happy_payload(&host, Rpc::LaunchThread);
    reuse["threadId"] = json!("t-shared");
    reuse["reuseExistingThread"] = json!(true);
    forwarded(&host, "orchestration.launchThread", reuse.clone());
    reuse["projectId"] = json!("p-ro");
    refused(&host, "orchestration.launchThread", reuse);
    let mut read_only = happy_payload(&host, Rpc::LaunchThread);
    read_only["projectId"] = json!("p-ro");
    refused(&host, "orchestration.launchThread", read_only);
    let mut escaping = happy_payload(&host, Rpc::LaunchThread);
    escaping["workspaceStrategy"] =
        json!({"type": "existing_worktree", "worktreePath": host.path("other")});
    refused(&host, "orchestration.launchThread", escaping);
}

#[test]
fn revoking_a_share_stops_running_streams() {
    let mut host = Host::new();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        3,
        "orchestration.subscribeThread",
        json!({"threadId": "t-shared"}),
    );
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "event"}]}),
    );
    assert_eq!(out.client.len(), 1);

    host.grant.projects.remove("p-shared");
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "event", "text": "after revoke"}]}),
    );
    assert_eq!(out.close, Some(Close::RESYNC));
    assert!(!out.client.join("").contains("after revoke"));
    assert!(denied(&parse(&out.client)[0]));
    assert_eq!(parse(&out.client)[0]["requestId"], 3);
    assert_eq!(
        parse(&out.upstream),
        vec![json!({"_tag": "Interrupt", "requestId": id})]
    );
    // Whatever T3 still sends for it goes nowhere.
    let late = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "event"}]}),
    );
    assert!(late.client.is_empty() && late.upstream.is_empty());
}

#[test]
fn the_friends_own_new_threads_do_not_force_a_resync() {
    let mut host = Host::new();
    let mut s = session();
    s.on_client_frame(&host.policy(), &request(1, "server.probe", json!({})));
    record(&mut host, "t-mine");
    assert_eq!(
        s.on_client_frame(&host.policy(), &request(2, "server.probe", json!({})))
            .close,
        None
    );
    share_dev_servers(&mut host.grant);
    assert_eq!(
        s.on_client_frame(&host.policy(), &request(3, "server.probe", json!({})))
            .close,
        Some(Close::RESYNC)
    );
}

#[test]
fn grant_changes_without_frames_are_judged_the_same_way() {
    let mut host = Host::new();
    let mut s = session();
    assert_eq!(
        s.on_grant(&host.grant),
        Output::default(),
        "the first grant is no change"
    );
    record(&mut host, "t-mine");
    assert_eq!(s.closes_for(&host.grant), None);
    assert_eq!(s.on_grant(&host.grant), Output::default());
    host.grant.paused = true;
    assert_eq!(s.closes_for(&host.grant), Some(Close::RESYNC));
    assert_eq!(s.on_grant(&host.grant).close, Some(Close::RESYNC));
}

/// `t-shared` alone is selected, and `session`'s shell subscriptions under `ids` have had their
/// snapshot: the host, and the ids T3 sees them under.
fn open_shells<const N: usize>(session: &mut Session, ids: [u64; N]) -> (Host, [Value; N]) {
    let mut host = Host::new();
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    let ids = ids.map(|id| {
        let id = open(
            session,
            &host,
            id,
            "orchestration.subscribeShell",
            json!({}),
        );
        let snapshot = snapshot_item(fixtures::world_snapshot());
        assert_eq!(shell_item(session, &host, &id, snapshot).client.len(), 1);
        id
    });
    (host, ids)
}

fn shell_item(session: &mut Session, host: &Host, id: &Value, item: Value) -> Output {
    let chunk = json!({"_tag": "Chunk", "requestId": id, "values": [item]});
    server(session, host, chunk)
}

fn updated(id: &str, project: &str) -> Value {
    json!({"kind": "thread.updated", "sequence": 11, "location": "active",
        "thread": fixtures::thread_shell(id, project, None)})
}

/// T3 sends `item`, which is withheld and acknowledged.
fn withhold(session: &mut Session, host: &Host, id: &Value, item: Value) {
    let out = shell_item(session, host, id, item);
    assert!(out.client.is_empty(), "{:?}", out.client);
    assert_eq!(
        parse(&out.upstream),
        [json!({"_tag": "Ack", "requestId": id})]
    );
}

/// The host records chat `id` in `p-shared` as one the friend started.
fn record(host: &mut Host, id: &str) {
    host.grant
        .created_threads
        .entry(ProjectId::new("p-shared"))
        .or_default()
        .insert(ThreadId::new(id));
}

/// The output that makes the friend's shell subscription `id` reload, and nothing else.
fn reload(id: u64) -> Output {
    let chunk =
        json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "snapshot-required"}]});
    Output {
        client: vec![chunk.to_string()],
        ..Output::default()
    }
}

#[test]
fn a_new_chat_whose_update_was_withheld_reloads_the_shell_once() {
    let mut s = session();
    let (mut host, [missed, caught_up]) = open_shells(&mut s, [1, 2]);
    withhold(&mut s, &host, &missed, updated("t-mine", "p-shared"));
    record(&mut host, "t-mine");
    assert_eq!(s.closes_for(&host.grant), None);
    assert_eq!(
        s.on_grant(&host.grant),
        reload(1),
        "also after `closes_for`"
    );
    assert_eq!(s.on_grant(&host.grant), Output::default());

    // The other subscription has yet to get the update.
    let out = shell_item(&mut s, &host, &caught_up, updated("t-mine", "p-shared"));
    assert_eq!(parse(&out.client)[0]["values"][0]["thread"]["id"], "t-mine");

    // The friend acks T3's snapshot, the reload and T3's next chunk; T3 hears of its own two.
    let acks = |s: &mut Session, host: &Host, n: usize| -> usize {
        let ack = json!({"_tag": "Ack", "requestId": 1}).to_string();
        (0..n)
            .map(|_| s.on_client_frame(&host.policy(), &ack).upstream.len())
            .sum()
    };
    assert_eq!(acks(&mut s, &host, 2), 1);
    let out = shell_item(&mut s, &host, &missed, updated("t-shared", "p-shared"));
    assert_eq!((out.client.len(), out.upstream.len()), (1, 0));
    assert_eq!(acks(&mut s, &host, 1), 1);
}

#[test]
fn a_frame_judged_by_the_new_grant_first_reloads_the_shell_too() {
    let mut s = session();
    let (mut host, [id]) = open_shells(&mut s, [1]);
    withhold(&mut s, &host, &id, updated("t-mine", "p-shared"));
    record(&mut host, "t-mine");
    let pong = json!({"_tag": "Pong"});
    let out = server(&mut s, &host, pong.clone());
    assert_eq!(out.client[..1], reload(1).client);
    assert_eq!(parse(&out.client[1..]), [pong]);
    assert_eq!(s.on_grant(&host.grant), Output::default());
}

/// T3's snapshot with the new chats `ids` in `p-shared`.
fn snapshot_with(ids: &[&str]) -> Value {
    let mut snapshot = fixtures::world_snapshot();
    let threads = snapshot["threads"].as_array_mut().unwrap();
    threads.extend(
        ids.iter()
            .map(|id| fixtures::thread_shell(id, "p-shared", None)),
    );
    snapshot_item(snapshot)
}

/// Two chats started at once: the shell that reloads for the first is sent before the second is
/// recorded, and T3 does not send the second again.
#[test]
fn a_new_chat_a_reloaded_shell_withheld_reloads_it_once_more() {
    let mut s = session();
    let (mut host, [old]) = open_shells(&mut s, [1]);
    withhold(&mut s, &host, &old, updated("t-a", "p-shared"));
    withhold(&mut s, &host, &old, updated("t-b", "p-shared"));
    record(&mut host, "t-a");
    assert_eq!(s.on_grant(&host.grant), reload(1));

    // As T3's client reloads: the old subscription ends, a new one starts with a snapshot.
    let interrupt = json!({"_tag": "Interrupt", "requestId": 1}).to_string();
    s.on_client_frame(&host.policy(), &interrupt);
    server(&mut s, &host, exit_success(&old, Value::Null));
    let subscribe = "orchestration.subscribeShell";
    let id = open(&mut s, &host, 2, subscribe, json!({}));
    let out = shell_item(&mut s, &host, &id, snapshot_with(&["t-a", "t-b"]));
    assert!(out.client[0].contains("t-a") && !out.client[0].contains("t-b"));
    assert_eq!(s.on_grant(&host.grant), Output::default(), "no loop");

    record(&mut host, "t-b");
    assert_eq!(s.on_grant(&host.grant), reload(2));
    // The snapshot it reloads with shows both: nothing is left to reload for.
    let out = shell_item(&mut s, &host, &id, snapshot_with(&["t-a", "t-b"]));
    assert!(out.client[0].contains("t-a") && out.client[0].contains("t-b"));
    assert_eq!(s.on_grant(&host.grant), Output::default(), "no loop");
    record(&mut host, "t-later");
    assert_eq!(s.on_grant(&host.grant), Output::default());
}

/// A snapshot replaces what updates before it withheld: a chat it has still counts, once, and
/// one it lacks no longer does.
#[test]
fn a_snapshot_after_a_withheld_update_decides_whether_the_shell_reloads() {
    let mut s = session();
    let (mut host, [id]) = open_shells(&mut s, [1]);
    withhold(&mut s, &host, &id, updated("t-mine", "p-shared"));
    withhold(&mut s, &host, &id, updated("t-gone", "p-shared"));
    let out = shell_item(&mut s, &host, &id, snapshot_with(&["t-mine"]));
    assert!(!out.client[0].contains("t-mine"));
    record(&mut host, "t-gone");
    assert_eq!(s.on_grant(&host.grant), Output::default());
    record(&mut host, "t-mine");
    assert_eq!(s.on_grant(&host.grant), reload(1));
    assert_eq!(s.on_grant(&host.grant), Output::default());
}

/// Chats a snapshot hides that stay hidden: someone else's, one of a project that is not
/// shared, and one that moved there or was deleted before it was recorded.
#[test]
fn shells_do_not_reload_for_chats_of_their_snapshot_that_stay_hidden() {
    let mut s = session();
    let (mut host, [id]) = open_shells(&mut s, [1]);
    let hidden = ["t-theirs", "t-moved", "t-deleted"];
    shell_item(&mut s, &host, &id, snapshot_with(&hidden));
    withhold(&mut s, &host, &id, updated("t-moved", "p-other"));
    let deleted = json!({"kind": "thread.removed", "sequence": 12, "location": "active",
        "threadId": "t-deleted"});
    withhold(&mut s, &host, &id, deleted);
    for id in ["t-mine", "t-hidden", "t-moved", "t-deleted"] {
        record(&mut host, id);
        assert_eq!(s.on_grant(&host.grant), Output::default(), "{id}");
    }
}

#[test]
fn a_fork_whose_update_came_before_its_answer_reloads_the_shell() {
    let mut s = session();
    let (mut host, [shell]) = open_shells(&mut s, [1]);
    let fork = json!({"type": "thread.fork", "commandId": "c", "sourceThreadId": "t-shared",
        "targetThreadId": "t-mine", "sourcePoint": {"type": "latest_stable"}});
    let fork = open(&mut s, &host, 2, "orchestration.dispatchCommand", fork);
    withhold(&mut s, &host, &shell, updated("t-mine", "p-shared"));
    let answered = server(&mut s, &host, exit_success(&fork, json!({"sequence": 11})));
    assert_eq!(answered.client.len(), 1);
    let created = Event::ThreadCreated {
        project_id: ProjectId::new("p-shared"),
        thread_id: ThreadId::new("t-mine"),
    };
    assert_eq!(answered.events, [created]);
    record(&mut host, "t-mine");
    assert_eq!(s.on_grant(&host.grant), reload(1));
}

#[test]
fn shells_do_not_reload_for_chats_they_show_or_that_stay_hidden() {
    let mut s = session();
    let (mut host, [id]) = open_shells(&mut s, [1]);
    let removed = |id: &str| json!({"kind": "thread.removed", "sequence": 12, "location": "active", "threadId": id});

    // Recorded first: its row comes as usual.
    record(&mut host, "t-first");
    assert_eq!(s.on_grant(&host.grant), Output::default());
    let out = shell_item(&mut s, &host, &id, updated("t-first", "p-shared"));
    assert_eq!(out.client.len(), 1);

    // Someone else's chats, and one deleted before it was recorded.
    withhold(&mut s, &host, &id, updated("t-theirs", "p-shared"));
    withhold(&mut s, &host, &id, updated("t-hidden", "p-other"));
    withhold(&mut s, &host, &id, updated("t-deleted", "p-shared"));
    withhold(&mut s, &host, &id, removed("t-deleted"));
    record(&mut host, "t-deleted");
    assert_eq!(s.on_grant(&host.grant), Output::default());

    // The friend's own chats out of the share stay hidden, whether they moved after they were
    // recorded or before: a later new chat must not tell that they changed.
    let out = shell_item(&mut s, &host, &id, updated("t-first", "p-other"));
    assert_eq!(parse(&out.client)[0]["values"][0]["kind"], "thread.removed");
    withhold(&mut s, &host, &id, updated("t-first", "p-other"));
    withhold(&mut s, &host, &id, updated("t-moved", "p-shared"));
    withhold(&mut s, &host, &id, updated("t-moved", "p-other"));
    for new in ["t-moved", "t-mine"] {
        record(&mut host, new);
        assert_eq!(s.on_grant(&host.grant), Output::default(), "{new}");
    }

    // Moved back, its row comes as usual too.
    let out = shell_item(&mut s, &host, &id, updated("t-first", "p-shared"));
    assert_eq!(out.client.len(), 1);
    record(&mut host, "t-last");
    assert_eq!(s.on_grant(&host.grant), Output::default());
}

#[test]
fn a_changed_share_closes_the_socket_without_a_reload() {
    let mut s = session();
    let (mut host, [id]) = open_shells(&mut s, [1]);
    shell_item(&mut s, &host, &id, snapshot_with(&["t-listed"]));
    withhold(&mut s, &host, &id, updated("t-mine", "p-shared"));
    record(&mut host, "t-listed");
    record(&mut host, "t-mine");
    show(&mut host.grant, "p-shared", selected([]));
    assert_eq!(s.closes_for(&host.grant), Some(Close::RESYNC));
    let closed = Output {
        close: Some(Close::RESYNC),
        ..Output::default()
    };
    assert_eq!(s.on_grant(&host.grant), closed);
}

#[test]
fn oversized_requests_are_refused_without_closing() {
    let host = Host::new();
    let mut s = session();
    let prefix = br#"{"_tag":"Request","id":3,"tag":"assets.persistChatAttachments","payload":{"#;
    let out = s.on_oversized_client_frame(&host.policy(), prefix);
    assert_eq!(out.close, None);
    assert!(out.upstream.is_empty());
    let exit: Value = serde_json::from_str(&out.client[0]).unwrap();
    assert_eq!(exit["requestId"], 3);
    assert_eq!(
        exit["exit"]["cause"][0]["error"]["_tag"],
        "EnvironmentAuthorizationError"
    );
    assert_eq!(
        s.on_oversized_client_frame(&host.policy(), b"xxxx").close,
        Some(Close::TOO_BIG)
    );
}

#[test]
fn protocol_abuse_closes_the_socket() {
    let host = Host::new();
    for bad in [
        "not json".to_owned(),
        "[]".to_owned(),
        json!({"_tag": "Request", "id": 1.5, "tag": "server.probe"}).to_string(),
    ] {
        assert_eq!(
            session().on_client_frame(&host.policy(), &bad).close,
            Some(Close::VIOLATION),
            "{bad}"
        );
    }
    let huge = format!(
        r#"{{"_tag":"Request","id":1,"tag":"server.probe","payload":"{}"}}"#,
        "x".repeat(frame::MAX_CLIENT_FRAME_BYTES)
    );
    assert_eq!(
        session().on_client_frame(&host.policy(), &huge).close,
        Some(Close::VIOLATION)
    );

    let mut s = session();
    let twice = format!(
        "[{},{}]",
        request(
            1,
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"})
        ),
        request(1, "server.probe", json!({}))
    );
    assert_eq!(
        s.on_client_frame(&host.policy(), &twice).close,
        Some(Close::VIOLATION)
    );

    assert_eq!(
        session().on_server_frame(&host.policy(), "garbage").close,
        Some(Close::UPSTREAM)
    );
}

#[test]
fn batched_frames_are_judged_message_by_message() {
    let host = Host::new();
    let mut s = session();
    let batch = format!(
        "[{},{},{}]",
        request(
            1,
            "orchestration.subscribeThread",
            json!({"threadId": "t-shared"})
        ),
        request(
            2,
            "orchestration.subscribeThread",
            json!({"threadId": "t-hidden"})
        ),
        json!({"_tag": "Ping"}),
    );
    let out = s.on_client_frame(&host.policy(), &batch);
    let up = parse(&out.upstream);
    assert_eq!(up.len(), 2);
    assert_eq!(up[0]["payload"]["threadId"], "t-shared");
    assert_eq!(up[1], json!({"_tag": "Ping"}));
    assert!(denied(&parse(&out.client)[0]));
}

#[test]
fn acks_interrupts_and_answers_only_flow_for_forwarded_requests() {
    let host = Host::new();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "orchestration.subscribeThread",
        json!({"threadId": "t-shared"}),
    );
    s.on_client_frame(
        &host.policy(),
        &request(
            2,
            "orchestration.subscribeThread",
            json!({"threadId": "t-hidden"}),
        ),
    );
    let out = s.on_client_frame(&host.policy(), &json!([{"_tag": "Ack", "requestId": 1}, {"_tag": "Ack", "requestId": 2},
        {"_tag": "Interrupt", "requestId": 2}, {"_tag": "Interrupt", "requestId": "1"}, {"_tag": "Interrupt", "requestId": 1}]).to_string());
    assert_eq!(
        parse(&out.upstream),
        vec![
            json!({"_tag": "Ack", "requestId": id}),
            json!({"_tag": "Interrupt", "requestId": id})
        ]
    );

    // T3 answering an id that was never forwarded (or a string twin of one) is dropped.
    for spoof in [
        json!({"_tag": "Chunk", "requestId": 1, "values": [{"secret": 1}]}),
        json!({"_tag": "Chunk", "requestId": 2, "values": [{"secret": 1}]}),
        json!({"_tag": "Exit", "requestId": id.to_string(), "exit": {"_tag": "Success", "value": {"secret": 1}}}),
    ] {
        let out = server(&mut s, &host, spoof);
        assert!(out.client.is_empty());
    }
    let exit = server(&mut s, &host, exit_success(&id, Value::Null));
    assert_eq!(
        parse(&exit.client),
        vec![exit_success(&json!(1), Value::Null)]
    );
    // The request is gone, and so are its ids.
    assert!(
        server(
            &mut s,
            &host,
            json!({"_tag": "Chunk", "requestId": id, "values": [1]})
        )
        .client
        .is_empty()
    );
    let ack = s.on_client_frame(
        &host.policy(),
        &json!({"_tag": "Ack", "requestId": 1}).to_string(),
    );
    assert!(ack.upstream.is_empty());
}

#[test]
fn request_headers_never_reach_t3() {
    let host = Host::new();
    let mut s = session();
    let frame = json!({"_tag": "Request", "id": "x", "tag": "server.probe", "payload": {}, "headers": [["authorization", "Bearer stolen"]], "traceId": "t"});
    let out = s.on_client_frame(&host.policy(), &frame.to_string());
    assert_eq!(
        parse(&out.upstream)[0],
        json!({"_tag": "Request", "id": 0, "tag": "server.probe", "payload": {}, "headers": []})
    );
}

#[test]
fn defects_end_all_pending_requests_without_their_detail() {
    let host = Host::new();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "orchestration.subscribeThread",
        json!({"threadId": "t-shared"}),
    );
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Defect", "defect": "Encode failed for {\"title\": \"secret of t-hidden\"}"}),
    );
    assert_eq!(parse(&out.client), vec![frame::defect()]);
    assert!(
        server(
            &mut s,
            &host,
            json!({"_tag": "Chunk", "requestId": id, "values": [1]})
        )
        .client
        .is_empty()
    );
}

#[test]
fn minted_urls_and_uploads() {
    let host = Host::new();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "attachments.createUploadUrl",
        json!({"name": "a.png", "mimeType": "image/png", "sizeBytes": 3}),
    );
    let out = server(
        &mut s,
        &host,
        exit_success(
            &id,
            json!({"attachmentId": "pending-0123abcd-0123-4567-89ab-0123456789ab", "relativeUrl": "/api/attachments/upload/tok", "expiresAt": 77}),
        ),
    );
    assert_eq!(
        out.events,
        vec![Event::UrlMinted(crate::minted::MintedUrl::new(
            "/api/attachments/upload/tok".into(),
            Some(77),
            Guard::MaySend,
            None,
        ))]
    );
    let mine = s.on_client_frame(
        &host.policy(),
        &request(
            2,
            "attachments.delete",
            json!({"attachmentId": "pending-0123abcd-0123-4567-89ab-0123456789ab"}),
        ),
    );
    assert_eq!(mine.upstream.len(), 1);
    let theirs = s.on_client_frame(
        &host.policy(),
        &request(
            3,
            "attachments.delete",
            json!({"attachmentId": "t-shared-0123abcd-0123-4567-89ab-0123456789ab"}),
        ),
    );
    assert!(theirs.upstream.is_empty());

    let read_only = {
        let mut h = Host::new();
        edit_access(&mut h.grant, "p-shared", |a| a.preset = Preset::ReadOnly);
        h
    };
    refused(&read_only, "attachments.createUploadUrl", json!({}));
}

#[test]
fn terminals_follow_the_terminal_grant() {
    let mut host = Host::new();
    let write = json!({"threadId": "t-shared", "terminalId": "x", "data": "rm -rf ~\n"});
    refused(
        &host,
        "terminal.observe",
        json!({"threadId": "t-shared", "terminalId": "x"}),
    );
    refused(&host, "subscribeTerminalMetadata", json!({}));
    host.grant.terminal = TerminalAccess::View;
    forwarded(
        &host,
        "terminal.observe",
        json!({"threadId": "t-shared", "terminalId": "x"}),
    );
    forwarded(&host, "subscribeTerminalMetadata", json!({}));
    refused(&host, "terminal.write", write.clone());
    host.grant.terminal = TerminalAccess::Control;
    forwarded(&host, "terminal.write", write.clone());
    let mut hidden = write;
    hidden["threadId"] = json!("t-hidden");
    refused(&host, "terminal.write", hidden);
}

#[test]
fn thread_title_requests_are_narrowed_to_visible_ids() {
    let host = Host::new();
    let up = forwarded(
        &host,
        "orchestration.getThreadTitles",
        json!({"threadIds": ["t-hidden", "t-shared"]}),
    );
    assert_eq!(up["payload"]["threadIds"], json!(["t-shared"]));
    let (up, down) = send(
        &host,
        &mut session(),
        "orchestration.getThreadTitles",
        json!({"threadIds": ["t-hidden"]}),
    );
    assert!(up.is_none());
    assert_eq!(down[0]["exit"]["value"], json!({}));
}

#[test]
fn discovered_server_probes_cannot_name_urls() {
    let host = Host::new();
    let up = forwarded(
        &host,
        "subscribeDiscoveredLocalServers",
        json!({"configuredUrls": ["http://192.168.1.1"]}),
    );
    assert_eq!(up["payload"], json!({}));
}

#[test]
fn server_lists_catch_up_with_the_hosts_scan() {
    let mut host = Host::new();
    share_dev_servers(&mut host.grant);
    let scanned = host.world.dev_servers().to_vec();
    host.world.set_dev_servers(Vec::new());
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "subscribeDiscoveredLocalServers",
        json!({}),
    );
    let ports = |out: &Output| -> Vec<Value> {
        parse(&out.client)
            .iter()
            .map(|chunk| {
                assert_eq!(chunk["requestId"], 1);
                json!(
                    chunk["values"][0]["servers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s["port"].clone())
                        .collect::<Vec<_>>()
                )
            })
            .collect()
    };
    let list = json!({"_tag": "Chunk", "requestId": id, "values": [fixtures::servers_list()]});
    let first = server(&mut s, &host, list.clone());
    assert_eq!(ports(&first), [json!([])], "not scanned yet");
    assert!(
        ports(&s.on_world(&host.policy())).is_empty(),
        "nothing changed"
    );

    host.world.set_dev_servers(scanned);
    let caught_up = s.on_world(&host.policy());
    assert_eq!(ports(&caught_up), [json!([5173])]);
    assert!(caught_up.upstream.is_empty());
    assert!(s.on_world(&host.policy()).client.is_empty(), "already sent");

    // The friend acks T3's chunk and the session's; T3 only hears of its own.
    let ack = json!({"_tag": "Ack", "requestId": 1}).to_string();
    let acks = [&ack, &ack].map(|ack| s.on_client_frame(&host.policy(), ack).upstream.len());
    assert_eq!(acks.iter().sum::<usize>(), 1);
    assert_eq!(ports(&server(&mut s, &host, list)), [json!([5173])]);
    assert_eq!(
        parse(&s.on_client_frame(&host.policy(), &ack).upstream),
        [json!({"_tag": "Ack", "requestId": id})]
    );
}

#[test]
fn large_answers_are_split_for_clients_that_read_parts() {
    let host = Host::new();
    let mut s = Session::new(identity(), true);
    let id = open(
        &mut s,
        &host,
        1,
        "orchestration.getThreadProjection",
        json!({"threadId": "t-shared"}),
    );
    let big = "y".repeat(200_000);
    let out = server(&mut s, &host, exit_success(&id, json!(big)));
    assert!(out.client.len() > 1);
    assert!(out.client[0].starts_with('\u{1e}'));
}

#[test]
fn file_mentions_resolve_against_the_thread_workspace() {
    let host = Host::new();
    let message = |path: &str| {
        json!({"type": "message.dispatch", "commandId": "c", "threadId": "t-shared", "messageId": "m", "text": "look",
            "attachments": [], "dispatchMode": {"type": "start_immediately"},
            "context": {"version": 1, "records": [{"kind": "mention", "path": path}]}})
    };
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        message("src/lib.rs"),
    );
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        message(&host.path("shared/src/lib.rs")),
    );
    refused(
        &host,
        "orchestration.dispatchCommand",
        message("../other/secret.txt"),
    );
    refused(
        &host,
        "orchestration.dispatchCommand",
        message(&host.path("other/secret.txt")),
    );
}

// Regressions for the security review's proofs of concept: each attack must now fail.

/// T3 reads ids with `JSON.parse`, so 2^53 and 2^53+1 are one id there: a shell stream answered
/// under it once reached the friend through `server.probe`'s unfiltered entry.
#[test]
fn ids_t3_would_merge_are_refused_and_t3_only_sees_the_sessions_own() {
    let host = Host::new();
    let mut s = session();
    let unsafe_ids = format!(
        "[{},{}]",
        json!({"_tag":"Request","id": 9007199254740993u64,"tag":"orchestration.subscribeShell","payload":{},"headers":[]}),
        json!({"_tag":"Request","id": 9007199254740992u64,"tag":"server.probe","payload":{},"headers":[]})
    );
    let out = s.on_client_frame(&host.policy(), &unsafe_ids);
    assert_eq!(out.close, Some(Close::VIOLATION));
    assert!(out.upstream.is_empty());

    // Ids T3 tells apart from the friend's view or not, T3 gets fresh ones of its own.
    let mut s = session();
    let twins = format!(
        "[{},{}]",
        json!({"_tag":"Request","id": 9007199254740991u64,"tag":"orchestration.subscribeShell","payload":{},"headers":[]}),
        json!({"_tag":"Request","id": "9007199254740991","tag":"server.probe","payload":{},"headers":[]})
    );
    let out = s.on_client_frame(&host.policy(), &twins);
    let ids: Vec<Value> = parse(&out.upstream)
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    assert_eq!(ids, [json!(0), json!(1)]);
    let shell = server(
        &mut s,
        &host,
        json!({"_tag":"Chunk","requestId": 0, "values":[snapshot_item(fixtures::world_snapshot())]}),
    );
    let client = shell.client.join("");
    assert!(!client.contains("secret of t-hidden") && !client.contains("p-other"));
    assert_eq!(
        parse(&shell.client)[0]["requestId"],
        json!(9007199254740991u64)
    );
    let probe = server(&mut s, &host, exit_success(&json!(1), json!("ok")));
    assert_eq!(
        parse(&probe.client)[0]["requestId"],
        json!("9007199254740991")
    );
}

/// After the proxy ends a request, the friend may reuse its id; T3's late answers to the old
/// request must not reach the new one.
#[test]
fn late_answers_to_an_interrupted_request_never_reach_a_reused_id() {
    let mut host = Host::new();
    let mut s = session();
    let old = open(
        &mut s,
        &host,
        3,
        "orchestration.subscribeThread",
        json!({"threadId": "t-shared"}),
    );
    show(&mut host.grant, "p-shared", selected(["t-other-chat"]));
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": old, "values": [{"kind": "event"}]}),
    );
    assert!(denied(&parse(&out.client)[0]));
    let new = open(&mut s, &host, 3, "server.probe", json!({}));
    assert_ne!(old, new);
    let late = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": old, "values": [{"secret": "of t-shared"}]}),
    );
    assert!(late.client.is_empty());
    // Reusing an id while its request is live breaks the protocol.
    let again = s.on_client_frame(&host.policy(), &request(3, "server.probe", json!({})));
    assert_eq!(again.close, Some(Close::VIOLATION));
    assert!(again.upstream.is_empty());
}

/// The OS resolves `link/..` from the link's target; a lexical fold saw the shared root.
#[cfg(unix)]
#[test]
fn dot_dot_after_a_symlink_never_reaches_t3() {
    use std::os::unix::fs::symlink;
    let host = Host::new();
    fs::create_dir_all(host.root.join("other/deep")).unwrap();
    symlink(host.root.join("other/deep"), host.root.join("shared/link")).unwrap();
    let requested = format!("{}/link/../secret.txt", host.path("shared"));
    assert_eq!(
        fs::canonicalize(&requested).unwrap(),
        host.root.join("other/secret.txt")
    );
    refused(
        &host,
        "projects.readFile",
        json!({"cwd": host.path("shared"), "relativePath": requested}),
    );
    refused(
        &host,
        "projects.readFile",
        json!({"cwd": host.path("shared"), "relativePath": "link/../secret.txt"}),
    );
    refused(
        &host,
        "vcs.listRefs",
        json!({"cwd": format!("{}/link/..", host.path("shared"))}),
    );
}

/// A new chat in a writable project pointed its worktree at a read-only project's root, which
/// then took the writable preset.
#[test]
fn a_worktree_never_makes_another_projects_files_writable() {
    let mut host = Host::new();
    let ro = host.path("ro");
    let create = |worktree: &str| {
        json!({"type": "thread.create", "commandId": "c9", "threadId": "t-new", "projectId": "p-shared", "title": "x",
            "modelSelection": {}, "runtimeMode": "full-access", "interactionMode": "default", "branch": null, "worktreePath": worktree})
    };
    refused(&host, "orchestration.dispatchCommand", create(&ro));
    refused(
        &host,
        "orchestration.dispatchCommand",
        create(&host.path("other")),
    );
    let mut launch = happy_payload(&host, Rpc::LaunchThread);
    launch["workspaceStrategy"] = json!({"type": "existing_worktree", "worktreePath": ro});
    refused(&host, "orchestration.launchThread", launch);
    let mut message = json!({"type": "message.dispatch", "commandId": "c1", "threadId": "t-shared", "messageId": "m1", "text": "hi",
        "attachments": [], "dispatchMode": {"type": "defer_start", "workspaceStrategy": {"type": "existing_worktree", "worktreePath": ro}}});
    refused(&host, "orchestration.dispatchCommand", message.clone());

    // The project's own places stay usable.
    fs::create_dir_all(host.root.join("worktrees/feature")).unwrap();
    let mut shell = fixtures::thread_shell("t-wt", "p-shared", None);
    shell["worktreePath"] = json!(host.path("worktrees/feature"));
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 31, "location": "active", "thread": shell}))
        .unwrap();
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        create(&host.path("shared")),
    );
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        create(&host.path("worktrees/feature")),
    );
    message["dispatchMode"]["workspaceStrategy"]["worktreePath"] =
        json!(host.path("worktrees/feature"));
    forwarded(&host, "orchestration.dispatchCommand", message);
}

/// MCP app tools act for the agent without the approvals the cap forces on it.
#[test]
fn the_approval_cap_holds_mcp_app_tools_too() {
    let mut host = Host::new();
    cap_all(&mut host.grant);
    refused(
        &host,
        "mcpApps.callTool",
        json!({"threadId": "t-shared", "itemId": "i", "name": "delete_everything", "arguments": {}}),
    );
    refused(
        &host,
        "mcpApps.updateModelContext",
        json!({"threadId": "t-shared", "conversationThreadId": "t-shared"}),
    );
    forwarded(&host, "mcpApps.toolInfo", json!({"threadId": "t-shared"}));
}

/// A response record pointed the agent at a hidden thread; unknown record kinds passed unread.
#[test]
fn message_context_records_are_checked_or_refused() {
    let host = Host::new();
    let message = |record: Value| {
        json!({"type": "message.dispatch", "commandId": "c1", "createdBy": "user", "creationSource": "web",
            "threadId": "t-shared", "messageId": "m1", "text": "hi", "attachments": [],
            "context": {"version": 1, "records": [record]}, "dispatchMode": {"type": "start_immediately"}})
    };
    let response = |thread: &str| {
        json!({"version": 1, "contextId": "c1", "label": "r", "kind": "response", "itemId": "item-1",
            "citation": {"version": 1, "environmentId": "e", "threadId": thread, "messageId": "m", "text": "x",
                "start": 0, "end": 1, "prefix": "", "suffix": ""}})
    };
    refused(
        &host,
        "orchestration.dispatchCommand",
        message(response("t-hidden")),
    );
    refused(
        &host,
        "orchestration.dispatchCommand",
        message(json!({"kind": "future-kind", "payload": {"threadId": "t-hidden"}})),
    );
    let mut linked = response("t-shared");
    linked["subagents"] =
        json!([{"threadId": "t-sub", "title": "s", "environmentId": "other-machine"}]);
    refused(&host, "orchestration.dispatchCommand", message(linked));
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        message(response("t-other-chat")),
    );
    forwarded(
        &host,
        "orchestration.dispatchCommand",
        message(
            json!({"kind": "terminal", "terminalId": "t", "terminalLabel": "t", "lineStart": 0, "lineEnd": 1, "text": "ls"}),
        ),
    );
}

/// Error exits went out as T3 sent them, past a guard that no longer held.
#[test]
fn failed_exits_are_guarded_and_lose_their_detail() {
    let mut host = Host::new();
    let mut s = session();
    let failure = |id: &Value| json!({"_tag":"Exit","requestId": id,"exit":{"_tag":"Failure","cause":[{"_tag":"Die","defect":"detail of t-shared now in p-other"}]}});
    let id = open(
        &mut s,
        &host,
        3,
        "orchestration.getThreadProjection",
        json!({"threadId": "t-shared"}),
    );
    let out = server(&mut s, &host, failure(&id));
    assert!(!out.client[0].contains("detail of t-shared"));
    assert_eq!(parse(&out.client)[0]["requestId"], 3);
    assert_eq!(parse(&out.client)[0]["exit"]["cause"][0]["_tag"], "Die");

    let id = open(
        &mut s,
        &host,
        4,
        "orchestration.getThreadProjection",
        json!({"threadId": "t-shared"}),
    );
    host.world
        .apply_shell_item(
            &json!({"kind": "thread.updated", "sequence": 40, "location": "active",
            "thread": fixtures::thread_shell("t-shared", "p-other", None)}),
        )
        .unwrap();
    let out = server(&mut s, &host, failure(&id));
    assert!(denied(&parse(&out.client)[0]));
    assert!(!out.client[0].contains("detail of t-shared"));
}

#[test]
fn messages_carry_no_more_attachments_than_t3_takes() {
    let host = Host::new();
    let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
    let message = |count: usize| {
        let attachments: Vec<Value> = (0..count)
            .map(|_| json!({"type": "image", "id": format!("t-shared-{uuid}")}))
            .collect();
        json!({"type": "message.dispatch", "commandId": "c1", "threadId": "t-shared", "messageId": "m1", "text": "hi",
            "attachments": attachments, "dispatchMode": {"type": "start_immediately"}})
    };
    forwarded(&host, "orchestration.dispatchCommand", message(100));
    refused(&host, "orchestration.dispatchCommand", message(101));
}

/// T3 Code batches the metadata of every file chip and icon a session shows, the friend's own
/// files among them: one path outside the share must not fail the others.
#[test]
fn metadata_batches_answer_outside_paths_as_missing() {
    let mut host = Host::new();
    let lib = host.path("shared/src/lib.rs");
    let dotted = host.path("shared/./src/new.rs");
    let batch = json!({"paths": [lib, "/etc/hosts", "~/.ssh/id_rsa", host.path("other/secret.txt"),
        dotted, host.path("shared/../other/secret.txt")]});
    let mut s = session();
    let out = s.on_client_frame(
        &host.policy(),
        &request(1, "filesystem.getMetadata", batch.clone()),
    );
    let up = &parse(&out.upstream)[0];
    assert_eq!(
        up["payload"],
        json!({"paths": [lib, dotted]}),
        "only inside paths reach T3"
    );
    let file = json!({"kind": "file", "byteLength": 0});
    let out = server(
        &mut s,
        &host,
        exit_success(&up["id"], json!({"entries": [file, null], "extra": 1})),
    );
    assert_eq!(
        parse(&out.client)[0]["exit"]["value"],
        json!({"entries": [file, null, null, null, null, null]})
    );
    // T3 answering short leaves the rest missing.
    let mut s = session();
    let out = s.on_client_frame(
        &host.policy(),
        &request(1, "filesystem.getMetadata", batch.clone()),
    );
    let id = parse(&out.upstream)[0]["id"].clone();
    let out = server(&mut s, &host, exit_success(&id, json!({"entries": []})));
    assert_eq!(
        parse(&out.client)[0]["exit"]["value"]["entries"],
        json!([null, null, null, null, null, null])
    );
    // Nothing inside: answered here, nothing reaches T3.
    let (up, down) = send(
        &host,
        &mut session(),
        "filesystem.getMetadata",
        json!({"paths": ["/etc/hosts", host.path("other/secret.txt")]}),
    );
    assert!(up.is_none());
    assert_eq!(down[0]["exit"]["value"], json!({"entries": [null, null]}));
    // Malformed batches are still refused whole.
    for bad in [
        json!([]),
        json!([lib, 5]),
        json!([" x"]),
        json!(vec![lib.clone(); 65]),
    ] {
        refused(&host, "filesystem.getMetadata", json!({"paths": bad}));
    }
    // A share narrowed meanwhile refuses the answer; a paused friend reaches nothing.
    let mut s = session();
    let out = s.on_client_frame(
        &host.policy(),
        &request(1, "filesystem.getMetadata", batch.clone()),
    );
    let id = parse(&out.upstream)[0]["id"].clone();
    host.grant.paused = true;
    let out = server(
        &mut s,
        &host,
        exit_success(&id, json!({"entries": [file, file]})),
    );
    assert!(denied(&parse(&out.client)[0]));
    let (up, down) = send(&host, &mut session(), "filesystem.getMetadata", batch);
    assert!(up.is_none());
    assert_eq!(
        down[0]["exit"]["value"]["entries"],
        json!([null, null, null, null, null, null])
    );
}

/// The asset `resource` minted on `s`, as T3 names it `url`.
#[cfg(unix)]
fn mint_page(
    host: &Host,
    s: &mut Session,
    resource: Value,
    url: &str,
) -> crate::minted::MintedUrls {
    let id = open(
        s,
        host,
        1,
        "assets.createUrl",
        json!({ "resource": resource }),
    );
    let out = server(s, host, exit_success(&id, json!({"relativeUrl": url})));
    let mut minted = crate::minted::MintedUrls::default();
    for event in out.events {
        if let Event::UrlMinted(url) = event {
            minted.insert(url);
        }
    }
    minted
}

/// An HTML page loads its styles, scripts and images from its own token (T3's
/// `previewDependency`); each is judged against the share from the page's folder.
#[cfg(unix)]
#[test]
fn html_pages_load_their_sub_resources_inside_the_share_only() {
    use crate::http::{HttpDecision, decide};
    use std::os::unix::fs::symlink;
    let mut host = Host::new();
    for dir in ["shared/site/css", "shared/site/nested", "shared/nested2"] {
        fs::create_dir_all(host.root.join(dir)).unwrap();
    }
    fs::write(
        host.root.join("shared/site/index.html"),
        "<link href=css/a.css>",
    )
    .unwrap();
    symlink(host.root.join("other"), host.root.join("shared/site/leak")).unwrap();
    symlink(
        host.root.join("shared/site/index.html"),
        host.root.join("shared/page.html"),
    )
    .unwrap();
    // Other projects, not shared, inside the page's folder and beside it.
    for (id, dir) in [
        ("p-nested", "shared/site/nested"),
        ("p-nested2", "shared/nested2"),
    ] {
        let nested = fixtures::project_shell(id, &host.path(dir));
        host.world
            .apply_shell_item(
                &json!({"kind": "project.updated", "sequence": 30, "project": nested}),
            )
            .unwrap();
    }
    let get = |host: &Host, minted: &crate::minted::MintedUrls, path: &str| {
        matches!(
            decide(&host.policy(), minted, 0, "GET", path, ""),
            HttpDecision::Forward { .. }
        )
    };

    let page = json!({"_tag": "workspace-file", "threadId": "t-shared", "path": "site/index.html"});
    let minted = mint_page(&host, &mut session(), page, "/api/assets/tok/index.html");
    for served in [
        "/api/assets/tok/index.html",
        "/api/assets/tok/css/a.css",
        "/api/assets/tok/img/new%20logo.png",
    ] {
        assert!(get(&host, &minted, served), "{served}");
    }
    for refused in [
        "/api/assets/tok/leak/secret.txt",
        "/api/assets/tok/nested/x.css",
        "/api/assets/tok/../other/secret.txt",
        "/api/assets/tok/%2e%2e/other/secret.txt",
        "/api/assets/tok/css%2f..%2f..%2fother",
        "/api/assets/tok/css//a.css",
        "/api/assets/tok/%20a.css",
        "/api/assets/tok/a%ZZ.css",
        "/api/assets/other-token/css/a.css",
        "/api/assets/tok",
    ] {
        assert!(!get(&host, &minted, refused), "{refused}");
    }
    // T3 joins sub-resources to the page's folder as named, not where a link to it leads.
    let linked = json!({"_tag": "workspace-file", "threadId": "t-shared", "path": "page.html"});
    let minted = mint_page(&host, &mut session(), linked, "/api/assets/lnk/page.html");
    assert!(get(&host, &minted, "/api/assets/lnk/site/css/a.css"));
    assert!(!get(&host, &minted, "/api/assets/lnk/site/nested/x.css"));
    assert!(
        !get(&host, &minted, "/api/assets/lnk/nested2/x.css"),
        "beside the link, not beside the page it leads to"
    );
    // Only HTML pages, only workspace files: other tokens serve their one file.
    for (resource, url) in [
        (
            json!({"_tag": "workspace-file", "threadId": "t-shared", "path": "src/lib.rs"}),
            "/api/assets/one/lib.rs",
        ),
        (
            json!({"_tag": "media-file", "threadId": "t-shared", "path": "site/index.html"}),
            "/api/assets/one/index.html",
        ),
        (
            json!({"_tag": "draft-workspace-file", "cwd": host.path("shared"), "path": host.path("shared/site/index.html")}),
            "/api/assets/one/index.html",
        ),
    ] {
        let minted = mint_page(&host, &mut session(), resource, url);
        assert!(get(&host, &minted, url), "{url}");
        assert!(!get(&host, &minted, "/api/assets/one/css/a.css"), "{url}");
    }
    let draft = json!({"_tag": "draft-workspace-file", "cwd": host.path("shared/site"), "path": "INDEX.HTM"});
    let minted = mint_page(&host, &mut session(), draft, "/api/assets/drf/INDEX.HTM");
    assert!(get(&host, &minted, "/api/assets/drf/css/a.css"));

    // The page's project no longer shared, or the friend paused: nothing of it.
    let page = json!({"_tag": "workspace-file", "threadId": "t-shared", "path": "site/index.html"});
    let minted = mint_page(&host, &mut session(), page, "/api/assets/tok/index.html");
    host.grant.paused = true;
    assert!(!get(&host, &minted, "/api/assets/tok/css/a.css"));
    host.grant.paused = false;
    assert!(get(&host, &minted, "/api/assets/tok/css/a.css"));
    host.grant.projects.remove("p-shared");
    assert!(!get(&host, &minted, "/api/assets/tok/css/a.css"));
}

#[test]
fn chat_search_stays_within_the_shared_projects_it_names() {
    let mut host = Host::new();
    let up = forwarded(
        &host,
        "orchestration.searchThreads",
        json!({"query": "ab", "projectIds": ["p-other", "p-ro", "p-gone"], "olderSettledBefore": "x"}),
    );
    assert_eq!(
        up["payload"],
        json!({"query": "ab", "projectIds": ["p-ro"]})
    );
    assert!(
        forwarded(&host, "orchestration.searchThreads", json!({"query": "ab"}))["payload"]
            .get("projectIds")
            .is_none()
    );
    for none in [json!(["p-other"]), json!([])] {
        let (up, down) = send(
            &host,
            &mut session(),
            "orchestration.searchThreads",
            json!({"query": "ab", "projectIds": none}),
        );
        assert!(up.is_none(), "{none}");
        assert_eq!(down[0]["exit"]["value"], json!({"matches": []}));
    }
    refused(
        &host,
        "orchestration.searchThreads",
        json!({"query": "ab", "projectIds": "p-ro"}),
    );
    host.grant.paused = true;
    let (up, _) = send(
        &host,
        &mut session(),
        "orchestration.searchThreads",
        json!({"query": "ab", "projectIds": ["p-shared"]}),
    );
    assert!(up.is_none());
}

/// Listings and searches leave out what lies in a project nested in the shared one that is not
/// shared itself, and what a link leads out to.
#[test]
fn listings_and_searches_leave_out_unshared_nested_projects() {
    let mut host = Host::new();
    fs::create_dir_all(host.root.join("shared/nested")).unwrap();
    let nested = fixtures::project_shell("p-nested", &host.path("shared/nested"));
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 30, "project": nested}))
        .unwrap();
    fixtures::link_dir(host.root.join("other"), host.root.join("shared/link"));
    let shared = host.path("shared");
    let rows = |key: &str| {
        json!([{key: "src"}, {key: "src/lib.rs"}, {key: "nested"}, {key: "nested/a.rs"},
            {key: "link/secret.txt"}, {key: "gone/new.rs"}, {key: "../other/secret.txt"}])
    };
    for (tag, payload, list) in [
        (
            "projects.listEntries",
            json!({"cwd": shared, "directoryPath": ""}),
            "entries",
        ),
        (
            "projects.searchEntries",
            json!({"cwd": shared, "query": "a", "limit": 10}),
            "entries",
        ),
        ("projects.listIgnoredFiles", json!({"cwd": shared}), "files"),
        (
            "projects.searchContents",
            json!({"cwd": shared, "query": "a", "limit": 10,
            "caseSensitive": false, "wholeWord": false, "useRegex": false}),
            "matches",
        ),
    ] {
        let mut s = session();
        let id = open(&mut s, &host, 1, tag, payload);
        let out = server(
            &mut s,
            &host,
            exit_success(&id, json!({list: rows("path"), "truncated": false})),
        );
        let answer = &parse(&out.client)[0]["exit"]["value"];
        assert_eq!(
            answer[list],
            json!([{"path": "src"}, {"path": "src/lib.rs"}, {"path": "gone/new.rs"}]),
            "{tag}"
        );
        assert_eq!(answer["truncated"], false);
    }
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "filesystem.browse",
        json!({"partialPath": format!("{shared}/")}),
    );
    let entries: Vec<Value> = ["src", "nested", "link", "gone"]
        .iter()
        .map(|name| json!({"name": name, "fullPath": host.path(&format!("shared/{name}"))}))
        .collect();
    let out = server(
        &mut s,
        &host,
        exit_success(&id, json!({"parentPath": shared, "entries": entries})),
    );
    assert_eq!(
        parse(&out.client)[0]["exit"]["value"]["entries"],
        json!([entries[0], entries[3]]),
        "filesystem.browse"
    );
}

/// Diff file paths start at the repository's top (`:(top)` pathspecs, `<rev>:<path>`), which for
/// a project inside a larger repository lies above it: they are judged from there.
#[test]
fn diff_paths_of_a_project_inside_a_larger_repository_stay_inside_it() {
    let host = Host::new();
    host.repository("");
    fs::write(host.root.join("top-secret.txt"), "").unwrap();
    let shared = host.path("shared");
    let contents = |path: &str| json!({"cwd": shared, "oldPath": path, "newPath": path});
    let preview = |path: &str| json!({"cwd": shared, "file": {"path": path, "previousPath": null}});
    forwarded(
        &host,
        "review.getDiffFileContents",
        contents("shared/src/lib.rs"),
    );
    forwarded(&host, "review.getDiffPreview", preview("shared/src/new.rs"));
    forwarded(&host, "review.getDiffPreview", json!({"cwd": shared}));
    for outside in ["other/secret.txt", "top-secret.txt", "src/lib.rs"] {
        refused(&host, "review.getDiffFileContents", contents(outside));
        refused(&host, "review.getDiffPreview", preview(outside));
    }
    // A project that is its own repository reads as before.
    host.repository("shared");
    forwarded(&host, "review.getDiffFileContents", contents("src/lib.rs"));
    refused(
        &host,
        "review.getDiffFileContents",
        contents("../top-secret.txt"),
    );
}

/// A working tree's old side is read at `<baseRef>:<oldPath>`: a tree there reads the path from
/// anywhere in the repository, so only `HEAD` is taken.
#[test]
fn working_tree_diff_contents_read_only_head() {
    let host = Host::new();
    let contents = |kind: &str, base: Value| {
        json!({"cwd": host.path("shared"), "sourceKind": kind, "baseRef": base,
            "oldPath": "src/lib.rs", "newPath": "src/lib.rs"})
    };
    forwarded(
        &host,
        "review.getDiffFileContents",
        contents("working-tree", Value::Null),
    );
    forwarded(
        &host,
        "review.getDiffFileContents",
        contents("working-tree", json!("HEAD")),
    );
    for tree in ["4b825dc", "HEAD^{tree}", "main"] {
        refused(
            &host,
            "review.getDiffFileContents",
            contents("working-tree", json!(tree)),
        );
    }
    forwarded(
        &host,
        "review.getDiffFileContents",
        contents("branch-range", json!("main")),
    );
}

/// Errors T3 Code shows reach the friend as T3 Code words them, without what lies outside.
#[test]
fn file_and_git_errors_reach_the_friend_scrubbed() {
    let host = Host::new();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        "projects.listEntries",
        json!({"cwd": host.path("shared"), "directoryPath": "src"}),
    );
    let failure = |error: Value| {
        json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Failure",
        "cause": [{"_tag": "Fail", "error": error}]}})
    };
    let out = server(
        &mut s,
        &host,
        failure(
            json!({"_tag": "ProjectListEntriesError", "failure": "directory_list_failed",
            "cwd": "/Users/host/secret", "message": "Failed in '/Users/host/secret'."}),
        ),
    );
    let error = &parse(&out.client)[0]["exit"]["cause"][0]["error"];
    assert_eq!(
        error["message"],
        "The host's computer could not list this folder."
    );
    assert!(!out.client[0].contains("/Users/host"));
}

/// Git answers T3 gives for chat `thread` working in `cwd`, in a repository whose top is
/// `top`, with `files` changed (paths from `top`) and branches checked out at `worktrees`.
fn git_answers(
    thread: &str,
    cwd: &str,
    top: &str,
    files: &[&str],
    worktrees: &[Value],
) -> [(&'static str, Value, Value); 5] {
    let status_file = |path: &&str| json!({"path": path, "insertions": 2, "deletions": 1});
    let n = files.len() as u64;
    let local = json!({"isRepo": true, "hasPrimaryRemote": true, "isDefaultRef": false, "refName": "main",
        "hasWorkingTreeChanges": true, "branchChanges": {"baseRef": "main", "insertions": 90, "deletions": 9},
        "workingTree": {"rootPath": top, "insertions": 2 * n, "deletions": n,
            "files": files.iter().map(status_file).collect::<Vec<_>>()}});
    let mut status = local.clone();
    status.as_object_mut().unwrap().extend(
        json!({"hasUpstream": true, "aheadCount": 2, "behindCount": 0, "pr": null})
            .as_object()
            .unwrap()
            .clone(),
    );
    let patch: String = files
        .iter()
        .map(|path| format!("diff --git a/{path} b/{path}\nindex 1..2 100644\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-a\n+b\n"))
        .collect();
    let stat =
        |path: &&str| json!({"path": path, "previousPath": null, "additions": 1, "deletions": 1});
    let preview = json!({"cwd": cwd, "generatedAt": "x", "sources": [{"id": "s", "kind": "working-tree",
        "title": "Uncommitted", "commitSubject": "Fix the outer app", "baseRef": null, "headRef": null,
        "diff": patch, "diffHash": "h", "truncated": false, "files": files.iter().map(stat).collect::<Vec<_>>()}]});
    let refs: Vec<Value> = worktrees
        .iter()
        .enumerate()
        .map(|(i, path)| json!({"name": format!("b{i}"), "current": i == 0, "isDefault": i == 0, "worktreePath": path}))
        .collect();
    let refs = json!({"isRepo": true, "hasPrimaryRemote": true, "nextCursor": null,
        "totalCount": refs.len(), "refs": refs});
    let range = json!({"threadId": thread, "fromTurnCount": 0, "toTurnCount": 1});
    let mut turn = range.clone();
    turn["diff"] = json!(format!("{patch}\n\n[truncated]"));
    [
        ("vcs.refreshStatus", json!({"cwd": cwd}), status),
        (
            "subscribeVcsStatus",
            json!({"cwd": cwd}),
            json!({"_tag": "snapshot", "local": local, "remote": null}),
        ),
        ("vcs.listRefs", json!({"cwd": cwd}), refs),
        ("review.getDiffPreview", json!({"cwd": cwd}), preview),
        ("orchestration.getTurnDiff", range, turn),
    ]
}

/// The paths a seen Git answer to `tag` still names, and its working-tree totals if any.
fn git_paths(tag: &str, seen: &Value) -> (Vec<String>, Value) {
    let status = if tag == "subscribeVcsStatus" {
        &seen["local"]
    } else {
        seen
    };
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let paths = match tag {
        "vcs.refreshStatus" | "subscribeVcsStatus" => status["workingTree"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| text(&f["path"]))
            .collect(),
        "vcs.listRefs" => seen["refs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["worktreePath"].as_str().map(str::to_owned))
            .collect(),
        "review.getDiffPreview" => {
            let source = &seen["sources"][0];
            let mut paths: Vec<String> = source["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| text(&f["path"]))
                .collect();
            paths.extend(
                source["diff"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .filter_map(|l| l.strip_prefix("+++ b/"))
                    .map(str::to_owned),
            );
            paths
        }
        _ => seen["diff"]
            .as_str()
            .unwrap()
            .lines()
            .filter_map(|l| l.strip_prefix("+++ b/"))
            .map(str::to_owned)
            .collect(),
    };
    let mut seen_once = std::collections::HashSet::new();
    let paths: Vec<String> = paths
        .into_iter()
        .filter(|p| seen_once.insert(p.clone()))
        .collect();
    (paths, status["workingTree"]["insertions"].clone())
}

/// What the friend sees of `answer` to `tag`, a stream's chunk or a unary success.
fn git_seen(host: &Host, tag: &str, payload: Value, answer: Value) -> Value {
    let mut s = session();
    let id = open(&mut s, host, 1, tag, payload);
    let frame = if tag == "subscribeVcsStatus" {
        json!({"_tag": "Chunk", "requestId": id, "values": [answer]})
    } else {
        exit_success(&id, answer)
    };
    let out = parse(&server(&mut s, host, frame).client)[0].clone();
    if tag == "subscribeVcsStatus" {
        out["values"][0].clone()
    } else {
        out["exit"]["value"].clone()
    }
}

/// A project inside a larger repository: its Git answers keep what lies inside the share only.
#[test]
fn git_answers_of_a_project_inside_a_larger_repository_keep_only_the_share() {
    let host = Host::new();
    host.repository("");
    let (root, shared) = (host.root.to_str().unwrap().to_owned(), host.path("shared"));
    let files = ["shared/src/lib.rs", "other/secret.txt", "top-secret.txt"];
    let worktrees = [json!(root), json!(shared), json!(host.path("other"))];
    for (tag, payload, answer) in git_answers("t-shared", &shared, &root, &files, &worktrees) {
        let seen = git_seen(&host, tag, payload, answer);
        let (paths, insertions) = git_paths(tag, &seen);
        let kept = if tag == "vcs.listRefs" {
            shared.as_str()
        } else {
            "shared/src/lib.rs"
        };
        assert_eq!(paths, [kept], "{tag}: {seen}");
        let status = if tag == "subscribeVcsStatus" {
            &seen["local"]
        } else {
            &seen
        };
        if tag.contains("Status") {
            assert_eq!(insertions, 2, "{tag}: recounted");
            assert!(
                status.get("branchChanges").is_none(),
                "{tag}: whole-repository totals"
            );
            assert_eq!(
                status["workingTree"]["rootPath"],
                json!(root),
                "{tag}: the top the share lies in"
            );
            assert_eq!(status["hasWorkingTreeChanges"], true);
        }
        if tag == "review.getDiffPreview" {
            assert_eq!(
                seen["sources"][0]["commitSubject"], "Fix the outer app",
                "commit subjects stay"
            );
        }
        if tag == "orchestration.getTurnDiff" {
            assert!(seen["diff"].as_str().unwrap().ends_with("\n\n[truncated]"));
        }
        if tag == "vcs.listRefs" {
            assert_eq!(seen["refs"][2]["name"], "b2", "branch names stay");
        }
    }
    let [status, ..] = git_answers("t-shared", &shared, &root, &files[1..], &worktrees);
    let seen = git_seen(&host, status.0, status.1, status.2);
    assert_eq!(seen["hasWorkingTreeChanges"], false);
    assert_eq!(seen["workingTree"]["insertions"], 0);
    let [(tag, payload, mut answer), ..] =
        git_answers("t-shared", &shared, &root, &files, &worktrees);
    answer["workingTree"]["rootPath"] = json!(host.path("other"));
    let seen = git_seen(&host, tag, payload, answer);
    assert!(
        seen["workingTree"].get("rootPath").is_none(),
        "a root elsewhere"
    );
    let remote = json!({"_tag": "remoteUpdated", "remote": {"hasUpstream": true, "aheadCount": 1, "behindCount": 0, "pr": null}});
    assert_eq!(
        git_seen(
            &host,
            "subscribeVcsStatus",
            json!({"cwd": shared}),
            remote.clone()
        ),
        remote
    );
    let commits = json!({"commits": [{"sha": "1", "subject": "Outer change", "committedAt": "x"}], "truncated": false});
    assert_eq!(
        git_seen(
            &host,
            "review.getBranchCommits",
            json!({"cwd": shared}),
            commits.clone()
        ),
        commits
    );

    // Shared only through "everything": what no project holds stays out all the same.
    let mut everything = Host::new();
    everything.repository("");
    everything.grant.projects.clear();
    everything.grant.all_projects = Some(crate::grant::test_support::project(
        Preset::ReadOnly,
        crate::grant::ChatScope::All,
    ));
    let files = ["shared/src/lib.rs", "other/secret.txt", "top-secret.txt"];
    for (tag, payload, answer) in
        git_answers("t-shared", &everything.path("shared"), &root, &files, &[])
    {
        if tag == "vcs.listRefs" {
            continue;
        }
        let (paths, _) = git_paths(tag, &git_seen(&everything, tag, payload, answer));
        assert_eq!(paths, ["shared/src/lib.rs", "other/secret.txt"], "{tag}");
    }
}

/// A project nested in a shared one that is not shared itself: the repository is the shared
/// project's, but its changes and patches under the nested folder stay out, even read-only.
#[test]
fn git_answers_leave_out_unshared_nested_projects() {
    let mut host = Host::new();
    host.repository("shared");
    fs::create_dir_all(host.root.join("shared/payments")).unwrap();
    let nested = fixtures::project_shell("p-payments", &host.path("shared/payments"));
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 30, "project": nested}))
        .unwrap();
    edit_access(&mut host.grant, "p-shared", |a| a.preset = Preset::ReadOnly);
    let shared = host.path("shared");
    let files = ["src/lib.rs", "payments/ledger.rs"];
    let worktrees = [json!(shared), json!(host.path("shared/payments"))];
    for (tag, payload, answer) in git_answers("t-shared", &shared, &shared, &files, &worktrees) {
        let seen = git_seen(&host, tag, payload, answer);
        let (paths, insertions) = git_paths(tag, &seen);
        let kept = if tag == "vcs.listRefs" {
            shared.as_str()
        } else {
            "src/lib.rs"
        };
        assert_eq!(paths, [kept], "{tag}: {seen}");
        let status = if tag == "subscribeVcsStatus" {
            &seen["local"]
        } else {
            &seen
        };
        if tag.contains("Status") {
            assert_eq!(insertions, 2, "{tag}");
            assert!(status.get("branchChanges").is_none(), "{tag}");
            assert_eq!(
                status["workingTree"]["rootPath"],
                json!(shared),
                "{tag}: the root is shared"
            );
        }
    }
    // A chat's own worktree holding another project's folder.
    let mut host = Host::new();
    fs::create_dir_all(host.root.join("shared/wt/inner")).unwrap();
    fs::write(host.root.join("shared/wt/.git"), "gitdir: x").unwrap();
    let mut row = fixtures::thread_shell("t-wt", "p-shared", None);
    row["worktreePath"] = json!(host.path("shared/wt"));
    host.world
        .apply_shell_item(
            &json!({"kind": "thread.updated", "sequence": 30, "location": "active", "thread": row}),
        )
        .unwrap();
    let inner = fixtures::project_shell("p-inner", &host.path("shared/wt/inner"));
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 31, "project": inner}))
        .unwrap();
    let wt = host.path("shared/wt");
    for (tag, payload, answer) in git_answers("t-wt", &wt, &wt, &["x.rs", "inner/y.rs"], &[]) {
        if tag == "vcs.listRefs" {
            continue;
        }
        let (paths, _) = git_paths(tag, &git_seen(&host, tag, payload, answer));
        assert_eq!(paths, ["x.rs"], "{tag}");
    }
}

/// A project that is its own repository, closing nothing: Git's answers pass as T3 gives them.
#[test]
fn git_answers_of_a_projects_own_repository_are_unchanged() {
    let host = Host::new();
    host.repository("shared");
    // Inside a larger repository too: the nearest `.git` is the project's own.
    host.repository("");
    let shared = host.path("shared");
    let files = ["src/lib.rs", "src/new file.rs", "README.md"];
    let worktrees = [json!(shared), Value::Null];
    for (tag, payload, answer) in git_answers("t-shared", &shared, &shared, &files, &worktrees) {
        let seen = git_seen(&host, tag, payload, answer.clone());
        assert_eq!(seen.to_string(), answer.to_string(), "{tag}");
    }
}
