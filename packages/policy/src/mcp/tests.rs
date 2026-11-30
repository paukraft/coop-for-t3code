//! Agents' tool calls against the synthetic host (`fixtures::Host`): the table, the parity of
//! each tool with its app request, confinement, and the answers. Answer fixtures follow T3's
//! success schemas in `packages/contracts/src/orchestratorMcp.ts`, `project.ts`, `git.ts` and
//! `threadMetadataMcp.ts` (T3 0.1.13, `origin/main`), with what the filter must take out mixed in.

use super::table::{TOOL_TABLE, lookup};
use super::*;
use crate::fixtures::{self, Host};
use crate::grant::test_support::{
    cap, cap_all, edit_access, everything, grant_with, project, selected, show, with_access,
};
use crate::grant::{ChatScope, Grant, Preset};
use crate::ids::{ProjectId, ThreadId};
use crate::rpc::{Mine, Rpc};
use crate::shell::filter_snapshot;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn identity() -> Identity {
    Identity::new(b"host", b"friend", "Host")
}

fn judged(host: &Host, name: &str, arguments: Value) -> Judged {
    judge(
        &host.policy(),
        &identity(),
        name,
        arguments,
        Some("full-access/default"),
    )
}

/// The forwarded arguments, mode limit and pending answer rule.
fn forwarded(host: &Host, name: &str, arguments: Value) -> (Value, String, Pending) {
    match judged(host, name, arguments.clone()) {
        Judged::Forward {
            arguments,
            mode_limit,
            pending,
        } => (arguments, mode_limit, pending),
        Judged::Answer(answer) => panic!("{name} {arguments} answered: {}", answer.text),
    }
}

/// The failure a refused call answers with, `{code, message}`.
fn refused(host: &Host, name: &str, arguments: Value) -> Value {
    match judged(host, name, arguments.clone()) {
        Judged::Answer(ToolResult {
            is_error: true,
            text,
            events,
        }) => {
            assert!(events.is_empty());
            serde_json::from_str(&text).unwrap()
        }
        other => panic!("{name} {arguments} was not refused: {other:?}"),
    }
}

/// A result that needs no next page.
fn done(answered: Answered) -> ToolResult {
    match answered {
        Answered::Done(result) => result,
        Answered::Next { arguments, .. } => panic!("asked for another page: {arguments}"),
    }
}

/// T3's answer to a call, as the friend gets it: `Ok(value, events)` or `Err({code, message})`.
fn answered(host: &Host, pending: &Pending, value: Value) -> Result<(Value, Vec<Event>), Value> {
    let result = done(answer(
        pending,
        &host.policy(),
        &identity(),
        &value.to_string(),
        false,
    ));
    let text = serde_json::from_str(&result.text).unwrap();
    if result.is_error {
        assert!(result.events.is_empty());
        Err(text)
    } else {
        Ok((text, result.events))
    }
}

/// Every tool T3 forwards to a linked environment (`origin/main`: the toolkits' parameters with
/// `environmentId: OrchestratorMcpEnvironmentTarget`).
const FORWARDABLE: [&str; 46] = [
    "orchestrator_capabilities",
    "t3_workflow_stop",
    "schedule_task",
    "list_scheduled_tasks",
    "delete_scheduled_task",
    "t3_thread_list",
    "t3_thread_read",
    "t3_thread_update",
    "t3_thread_send",
    "t3_thread_wait",
    "t3_thread_interrupt",
    "t3_environment_read",
    "t3_environment_preferences_update",
    "t3_project_list",
    "t3_project_read",
    "t3_project_create",
    "t3_project_update",
    "t3_project_delete",
    "t3_project_clone",
    "t3_thread_launch",
    "link_pull_request",
    "link_pull_requests",
    "unlink_pull_request",
    "unlink_pull_requests",
    "list_thread_pull_requests",
    "watch_pull_request",
    "unwatch_pull_request",
    "write_pull_request_guides",
    "read_pull_request_guide",
    "pull_request_read",
    "pull_request_list",
    "pull_request_create",
    "pull_request_update",
    "pull_request_respond",
    "pull_request_review",
    "pull_request_merge",
    "ci_logs",
    "ci_rerun",
    "t3_thread_organize",
    "t3_queue",
    "t3_pending_request",
    "t3_thread_configure",
    "t3_thread_transfer",
    "t3_thread_search",
    "run_scheduled_task_now",
    "t3_worktree_list",
];

#[test]
fn every_forwardable_tool_has_a_decision_and_nothing_else_is_listed() {
    let listed: BTreeSet<&str> = TOOL_TABLE.iter().map(|(name, _)| *name).collect();
    assert_eq!(listed.len(), TOOL_TABLE.len(), "duplicate tool");
    assert_eq!(listed, FORWARDABLE.into_iter().collect());
    let host = Host::new();
    for (name, rule) in TOOL_TABLE {
        if *rule == table::Listed::Refused {
            let failure = refused(&host, name, json!({"threadId": "t-shared"}));
            assert_eq!(failure["code"], "capability_denied", "{name}");
        }
    }
    // Thread-only tools never come from another environment; nor do names T3 lacks.
    for name in [
        "delegate_task",
        "task_status",
        "t3_environment_links",
        "t3_attachment_prepare_upload",
        "t3_thread_send_attachments",
        "t3_worktree_handoff",
        "preview_open",
        "tool_search",
        "T3_THREAD_READ",
        "t3_thread_read ",
        "",
    ] {
        assert_eq!(lookup(name), None, "{name:?}");
        refused(&host, name, json!({}));
    }
}

#[test]
fn unknown_arguments_and_actions_are_refused_in_t3s_words() {
    let host = Host::new();
    // Taken off by the friend's T3 Code; here it would reach the host's own linked machines.
    let failure = refused(
        &host,
        "t3_thread_read",
        json!({"threadId": "t-shared", "environmentId": "env-host-link"}),
    );
    assert_eq!(failure["code"], "invalid_request");
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            r#"Invalid parameters for tool 't3_thread_read': Unknown argument "environmentId". Accepted arguments: threadId,"#
        ),
        "{message}"
    );
    let failure = refused(
        &host,
        "t3_project_list",
        json!({"a": 1, "b": 1, "c": 1, "d": 1, "e": 1, "f": 1, "g": 1}),
    );
    assert_eq!(
        failure["message"],
        r#"Invalid parameters for tool 't3_project_list': Unknown arguments "a", "b", "c", "d", "e" and 2 more. Accepted arguments: cursor, limit."#
    );
    refused(&host, "t3_thread_read", json!(["t-shared"]));
    // The newest page the friend's T3 Code asks for.
    forwarded(
        &host,
        "t3_thread_read",
        json!({"threadId": "t-shared", "beforePosition": 9_007_199_254_740_991_u64}),
    );
    for (name, action) in [
        ("t3_queue", "drop"),
        ("t3_pending_request", "approve"),
        ("t3_thread_organize", "delete"),
        ("t3_thread_update", "move"),
    ] {
        let failure = refused(
            &host,
            name,
            json!({"threadId": "t-shared", "action": action}),
        );
        assert_eq!(failure["code"], "invalid_request", "{name}");
    }
    refused(&host, "t3_queue", json!({"threadId": "t-shared"}));
}

#[test]
fn the_mode_limit_narrows_runs_under_the_approval_cap() {
    let mut host = Host::new();
    approval_thread(&mut host);
    let send = || json!({"threadId": "t-approval", "message": "hi"});
    let stop = || json!({"threadId": "t-shared", "stop": true});
    let read = || json!({"threadId": "t-shared"});
    let launch = || json!({"projectId": "p-shared", "title": "x"});
    let cases = [
        (
            false,
            "t3_thread_read",
            read(),
            None,
            Some("full-access/default"),
        ),
        (
            false,
            "t3_thread_send",
            send(),
            Some("auto/plan"),
            Some("auto/plan"),
        ),
        (
            true,
            "t3_thread_send",
            send(),
            Some("auto/plan"),
            Some("approval-required/plan"),
        ),
        (
            true,
            "t3_thread_launch",
            launch(),
            None,
            Some("approval-required/default"),
        ),
        // Stopping a chat that runs in full access stays possible under the cap, as in the app.
        (
            true,
            "t3_thread_interrupt",
            stop(),
            Some("auto/plan"),
            Some("auto/plan"),
        ),
        (false, "t3_thread_read", read(), Some("auto"), None),
        (false, "t3_thread_read", read(), Some("AUTO/plan"), None),
        (false, "t3_thread_read", read(), Some("auto/plan "), None),
        (false, "t3_thread_read", read(), Some("auto/plan/x"), None),
    ];
    for (capped, name, arguments, header, expected) in cases {
        host.grant = fixtures::grant();
        if capped {
            cap_all(&mut host.grant);
        }
        let judged = judge(&host.policy(), &identity(), name, arguments, header);
        match (judged, expected) {
            (Judged::Forward { mode_limit, .. }, Some(expected)) => {
                assert_eq!(mode_limit, expected, "{name} {header:?}")
            }
            (Judged::Answer(answer), None) => assert!(answer.is_error, "{header:?}"),
            (other, _) => panic!("{name} {header:?}: {other:?}"),
        }
    }
}

#[test]
fn client_request_ids_are_the_friends_own_and_stable() {
    let host = Host::new();
    let sent = |identity: &Identity, key: Value| {
        let arguments = json!({"threadId": "t-shared", "message": "hi", "clientRequestId": key});
        match judge(&host.policy(), identity, "t3_thread_send", arguments, None) {
            Judged::Forward { arguments, .. } => arguments["clientRequestId"].clone(),
            other => panic!("{other:?}"),
        }
    };
    let (friend, other) = (identity(), Identity::new(b"host", b"other", "Host"));
    let first = sent(&friend, json!("fwd:abc"));
    assert_eq!(first, sent(&friend, json!("fwd:abc")), "retries replay");
    assert_ne!(
        first,
        sent(&other, json!("fwd:abc")),
        "another friend's key"
    );
    assert_ne!(first, sent(&friend, json!("fwd:abd")));
    let first = first.as_str().unwrap();
    assert!(first.starts_with("coop:") && first.len() == 69, "{first}");
    assert!(first[5..].bytes().all(|b| b.is_ascii_hexdigit()));
    // A key already namespaced like ours is hashed again, never passed on.
    assert_ne!(sent(&other, json!(first)), json!(first));
    assert_eq!(sent(&friend, Value::Null), Value::Null);
    let (arguments, ..) = forwarded(
        &host,
        "t3_thread_launch",
        json!({"projectId": "p-shared", "title": "x", "clientRequestId": "delegate:t:k"}),
    );
    assert_ne!(arguments["clientRequestId"], "delegate:t:k");
    for bad in [json!(""), json!(" k"), json!(5)] {
        let arguments = json!({"threadId": "t-shared", "message": "hi", "clientRequestId": bad});
        refused(&host, "t3_thread_send", arguments);
    }
}

/// A chat of `p-shared` that runs in approval mode, which the approval cap lets runs start in.
fn approval_thread(host: &mut Host) {
    let mut thread = fixtures::thread_shell("t-approval", "p-shared", None);
    thread["runtimeMode"] = json!("approval-required");
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 30, "location": "active", "thread": thread}))
        .unwrap();
}

/// The grants the RPC tests judge by (`rpc/tests.rs`, `rpc/tests/capabilities.rs`).
fn grants() -> Vec<(&'static str, Grant)> {
    let organize = || {
        grant_with([
            ("p-shared", with_access(everything(), ChatScope::All)),
            ("p-ro", project(Preset::ReadOnly, ChatScope::All)),
        ])
    };
    let capped = |mut grant: Grant| {
        cap_all(&mut grant);
        grant
    };
    let paused = Grant {
        paused: true,
        ..fixtures::grant()
    };
    vec![
        ("two projects, two presets", fixtures::grant()),
        (
            "read-only",
            grant_with([("p-shared", project(Preset::ReadOnly, ChatScope::All))]),
        ),
        (
            "reply",
            grant_with([("p-shared", project(Preset::Reply, ChatScope::All))]),
        ),
        (
            "reply and new chats",
            grant_with([(
                "p-shared",
                project(Preset::ReplyAndNewChats, ChatScope::All),
            )]),
        ),
        (
            "selected chats",
            grant_with([(
                "p-shared",
                project(Preset::ReplyAndNewChats, selected(["t-shared"])),
            )]),
        ),
        ("paused", paused),
        ("approval cap", capped(fixtures::grant())),
        ("organize and git", organize()),
        ("organize and git, approval cap", capped(organize())),
    ]
}

const THREADS: [&str; 9] = [
    "t-shared",
    "t-sub",
    "t-other-chat",
    "t-side",
    "t-archived",
    "t-approval",
    "t-ro",
    "t-hidden",
    "t-unknown",
];
const PROJECTS: [&str; 4] = ["p-shared", "p-ro", "p-other", "p-unknown"];

/// Each allowed tool call on `thread`, with the app request it equals.
fn thread_calls(host: &Host, thread: &str) -> Vec<(&'static str, Value, (Rpc, Value))> {
    let read = || (Rpc::GetThreadProjection, json!({"threadId": thread}));
    let command = |kind: &str, fields: Value| {
        let mut command = json!({"type": kind, "commandId": "c", "threadId": thread});
        for (key, value) in fields.as_object().unwrap() {
            command[key] = value.clone();
        }
        (Rpc::DispatchCommand, command)
    };
    // The friend names a chat's folder in the app only while they see the chat.
    let cwd = host
        .policy()
        .thread_cwd(thread)
        .map_or_else(|| host.path("nowhere"), str::to_owned);
    let mut calls = vec![
        ("t3_thread_read", json!({}), read()),
        (
            "t3_thread_wait",
            json!({"timeoutMs": 100}),
            (Rpc::SubscribeThread, json!({"threadId": thread})),
        ),
        (
            "t3_worktree_list",
            json!({"query": "main"}),
            (Rpc::VcsListRefs, json!({"cwd": cwd})),
        ),
        (
            "t3_thread_send",
            json!({"message": "hi", "mode": "steer"}),
            command(
                "message.dispatch",
                json!({"messageId": "m", "text": "hi", "attachments": [], "createdBy": "user",
                    "creationSource": "web", "dispatchMode": {"type": "start_immediately"}}),
            ),
        ),
        (
            "t3_thread_interrupt",
            json!({}),
            command("run.interrupt", json!({})),
        ),
        (
            "t3_thread_interrupt",
            json!({"stop": true}),
            command("thread.stop", json!({})),
        ),
        (
            "t3_thread_update",
            json!({"action": "rename", "title": "x"}),
            command("thread.metadata.update", json!({"title": "x"})),
        ),
        (
            "t3_thread_update",
            json!({"action": "regenerate_title"}),
            command("thread.metadata.update", json!({"regenerateTitle": true})),
        ),
        (
            "t3_workflow_stop",
            json!({"subagentId": "n"}),
            (
                Rpc::StopWorkflow,
                json!({"threadId": thread, "subagentId": "n"}),
            ),
        ),
        ("t3_queue", json!({"action": "list"}), read()),
        (
            "t3_queue",
            json!({"action": "read", "queuedRunId": "r"}),
            read(),
        ),
        (
            "t3_queue",
            json!({"action": "edit", "queuedRunId": "r", "text": "x"}),
            command("queued-run.edit", json!({"runId": "r", "text": "x"})),
        ),
        (
            "t3_queue",
            json!({"action": "cancel", "queuedRunId": "r"}),
            command("queued-run.cancel", json!({"runId": "r"})),
        ),
        (
            "t3_queue",
            json!({"action": "reorder", "queuedRunId": "r", "beforeRunId": null}),
            command(
                "queued-run.reorder",
                json!({"runId": "r", "beforeRunId": null}),
            ),
        ),
        (
            "t3_queue",
            json!({"action": "promote_to_steer", "queuedRunId": "r", "targetRunId": "s"}),
            command(
                "queued-message.promote-to-steer",
                json!({"queuedRunId": "r", "targetRunId": "s"}),
            ),
        ),
        ("t3_pending_request", json!({"action": "list"}), read()),
        (
            "t3_pending_request",
            json!({"action": "read", "requestId": "q"}),
            read(),
        ),
        (
            "t3_pending_request",
            json!({"action": "respond", "requestId": "q", "answers": {"a": "b"}}),
            command(
                "runtime-request.respond",
                json!({"requestId": "q", "answers": {"a": "b"}}),
            ),
        ),
        ("t3_thread_configure", json!({}), read()),
        (
            "t3_thread_configure",
            json!({"modelSelection": {"instanceId": "codex", "model": "m"}}),
            command(
                "thread.model-selection.set",
                json!({"modelSelection": {"instanceId": "codex", "model": "m"}}),
            ),
        ),
    ];
    for (action, kind, fields) in [
        ("pin", "thread.pin", json!({})),
        ("unpin", "thread.unpin", json!({})),
        (
            "snooze",
            "thread.snooze",
            json!({"snoozedUntil": "2030-01-01T00:00:00.000Z"}),
        ),
        ("unsnooze", "thread.unsnooze", json!({"reason": "user"})),
        ("settle", "thread.settle", json!({})),
        ("unsettle", "thread.unsettle", json!({"reason": "user"})),
        ("archive", "thread.archive", json!({})),
        ("unarchive", "thread.unarchive", json!({})),
        ("mark_unread", "thread.mark-unread", json!({})),
    ] {
        let mut arguments = json!({"action": action});
        if action == "snooze" {
            arguments["snoozedUntil"] = fields["snoozedUntil"].clone();
        }
        calls.push(("t3_thread_organize", arguments, command(kind, fields)));
    }
    // What a send, a wait or a model change may carry besides the plain call.
    let message = json!({"messageId": "m", "text": "hi", "attachments": [], "createdBy": "user",
        "creationSource": "web", "dispatchMode": {"type": "start_immediately"}});
    calls.push((
        "t3_thread_send",
        json!({"message": "hi", "mode": "restart", "freshContext": true,
            "outputSchema": {"type": "object"}}),
        command("message.dispatch", message),
    ));
    calls.push((
        "t3_thread_wait",
        json!({"runId": "r9", "untilDelegatedWorkSettled": true}),
        (Rpc::SubscribeThread, json!({"threadId": thread})),
    ));
    let mode_pick = json!({"instanceId": "codex", "model": "m",
        "options": [{"id": "_t3/session-mode", "value": "bypassPermissions"}]});
    calls.push((
        "t3_thread_configure",
        json!({"modelSelection": mode_pick}),
        command(
            "thread.model-selection.set",
            json!({"modelSelection": mode_pick}),
        ),
    ));
    for (_, arguments, _) in calls.iter_mut() {
        arguments["threadId"] = json!(thread);
    }
    calls
}

/// Each allowed launch into `project`, with the `launchThread` it equals: workspaces (none, as
/// the app's composer would then ask for the project's folder), attachments and model options.
fn launch_calls(host: &Host, project: &str) -> Vec<(&'static str, Value, (Rpc, Value))> {
    let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
    let image = |id: String| json!([{"type": "image", "id": id, "name": "a.png", "mimeType": "image/png", "sizeBytes": 1}]);
    let root = json!({"type": "root"});
    let variants = [
        (
            json!({"workspaceStrategy": root}),
            json!({"workspaceStrategy": root}),
        ),
        (json!({}), json!({"workspaceStrategy": root})),
        (
            json!({"workspaceStrategy": null}),
            json!({"workspaceStrategy": root}),
        ),
        (
            json!({"workspaceStrategy": {"type": "worktree", "baseRef": "main", "branch": "t3/x"}}),
            json!({"workspaceStrategy": {"type": "worktree", "baseRef": "main", "branch": "t3/x"}}),
        ),
        (
            json!({"workspaceStrategy": {"type": "existing_worktree", "worktreePath": host.path("shared")}}),
            json!({"workspaceStrategy": {"type": "existing_worktree", "worktreePath": host.path("shared")}}),
        ),
        (
            json!({"attachments": image(format!("pending-{uuid}"))}),
            json!({"initialMessage": {"text": "hi", "attachments": image(format!("pending-{uuid}"))}}),
        ),
        (
            json!({"attachments": image(format!("t-hidden-{uuid}"))}),
            json!({"initialMessage": {"text": "hi", "attachments": image(format!("t-hidden-{uuid}"))}}),
        ),
        (
            json!({"modelSelection": {"instanceId": "codex", "model": "m",
                "options": [{"id": "_t3/session-mode", "value": "bypassPermissions"}]}}),
            json!({"modelSelection": {"instanceId": "codex", "model": "m",
                "options": [{"id": "_t3/session-mode", "value": "bypassPermissions"}]}}),
        ),
    ];
    variants
        .into_iter()
        .map(|(tool_extra, app_extra)| {
            let mut app = json!({"commandId": "c", "threadId": "t-launched", "projectId": project,
                "title": "x", "modelSelection": {}, "runtimeMode": "full-access",
                "interactionMode": "default", "workspaceStrategy": root,
                "initialMessage": {"text": "hi", "attachments": []}});
            let mut tool = json!({"projectId": project, "title": "x", "message": "hi"});
            for (target, extra) in [(&mut tool, tool_extra), (&mut app, app_extra)] {
                for (key, value) in extra.as_object().unwrap() {
                    target[key] = value.clone();
                }
            }
            ("t3_thread_launch", tool, (Rpc::LaunchThread, app))
        })
        .collect()
}

/// The gate for allow/deny: under every grant and whatever mode limit the friend's T3 Code
/// sends, every allowed tool call (with the extras it can carry) is allowed exactly where the
/// app request it equals is. It proves no more than that: what an allowed call then does is
/// compared in the tests of each rewrite (`model_options_*`, `launches_*`, `queued_*`).
#[test]
fn every_tool_call_is_allowed_exactly_where_its_app_request_is() {
    let mut host = Host::new();
    approval_thread(&mut host);
    let mut seen = BTreeSet::new();
    for (name, grant) in grants() {
        host.grant = grant;
        let mut calls = Vec::new();
        for thread in THREADS {
            calls.extend(thread_calls(&host, thread));
        }
        for project in PROJECTS {
            calls.extend(launch_calls(&host, project));
        }
        let policy = host.policy();
        for (tool, arguments, (rpc, mut payload)) in calls {
            seen.insert(tool);
            let app = crate::rpc::authorize(&policy, rpc, &mut payload, &Mine::default()).is_ok();
            for header in [
                None,
                Some("approval-required/plan"),
                Some("full-access/default"),
            ] {
                let call = judge(&policy, &identity(), tool, arguments.clone(), header);
                let agent = match &call {
                    Judged::Forward { .. } => true,
                    Judged::Answer(answer) => !answer.is_error,
                };
                assert_eq!(
                    agent, app,
                    "{name}: {tool} {arguments} {header:?}: {call:?}"
                );
            }
        }
    }
    let allowed: BTreeSet<&str> = TOOL_TABLE
        .iter()
        .filter(|(_, rule)| matches!(rule, table::Listed::Allowed(_)))
        .map(|(tool, _)| *tool)
        .collect();
    let by_rows = [
        "orchestrator_capabilities",
        "t3_project_list",
        "t3_project_read",
    ]
    .into_iter()
    .chain(["t3_thread_list", "t3_thread_search"]);
    assert_eq!(
        allowed,
        seen.into_iter().chain(by_rows).collect(),
        "tools compared elsewhere: `answers_name_what_the_shell_shows`"
    );
}

/// The reads the app answers with the shell (`orchestration.subscribeShell`) show the projects
/// and chats the friend's filtered shell shows, under every grant.
#[test]
fn answers_name_what_the_shell_shows() {
    let mut host = Host::new();
    let snapshot = fixtures::world_snapshot();
    let all_threads: Vec<Value> = snapshot["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let parent = t["lineage"]["parentThreadId"].as_str();
            list_item(
                t["id"].as_str().unwrap(),
                t["projectId"].as_str().unwrap(),
                parent,
            )
        })
        .collect();
    let all_projects: Vec<Value> = PROJECTS[..3]
        .iter()
        .map(|id| project_row(id, &host.path("shared")))
        .collect();
    for (name, grant) in grants() {
        host.grant = grant;
        let mut shell = snapshot.clone();
        let projects = filter_snapshot(&host.policy(), &mut shell).projects;
        let ids = |rows: &Value, key: &str| -> BTreeSet<String> {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|row| row[key].as_str().unwrap().to_owned())
                .collect()
        };
        // T3 lists and searches active chats.
        let threads = ids(&shell["threads"], "id");
        let listed = match judged(&host, "t3_thread_list", json!({"allProjects": true})) {
            Judged::Forward { pending, .. } => {
                let answer = json!({"projectId": null, "currentThreadId": null,
                    "threads": all_threads, "nextCursor": null, "total": all_threads.len()});
                let (value, _) = answered(&host, &pending, answer).unwrap();
                ids(&value["threads"], "threadId")
            }
            Judged::Answer(_) => BTreeSet::new(),
        };
        assert_eq!(listed, threads, "{name}: listed");
        let found = match judged(&host, "t3_thread_search", json!({"query": "chat"})) {
            Judged::Forward { pending, .. } => {
                let matches: Vec<Value> = all_threads
                    .iter()
                    .map(|t| {
                        json!({"threadId": t["threadId"], "projectId": t["projectId"],
                        "title": t["title"], "source": "title"})
                    })
                    .collect();
                let (value, _) = answered(&host, &pending, json!({"matches": matches})).unwrap();
                ids(&value["matches"], "threadId")
            }
            Judged::Answer(_) => BTreeSet::new(),
        };
        assert_eq!(found, threads, "{name}: found");
        let listed = match judged(&host, "t3_project_list", json!({})) {
            Judged::Forward { pending, .. } => {
                let answer = json!({"projects": all_projects, "nextCursor": null});
                let (value, _) = answered(&host, &pending, answer).unwrap();
                ids(&value["projects"], "id")
            }
            Judged::Answer(_) => BTreeSet::new(),
        };
        assert_eq!(listed, projects.clone().into_iter().collect(), "{name}");
        for id in PROJECTS {
            let read = judged(&host, "t3_project_read", json!({"projectId": id}));
            assert_eq!(
                matches!(read, Judged::Forward { .. }),
                projects.contains(id),
                "{name}: {id}"
            );
        }
        let capabilities = judged(&host, "orchestrator_capabilities", json!({}));
        assert_eq!(
            matches!(capabilities, Judged::Forward { .. }),
            !host.grant.paused,
            "{name}"
        );
    }
}

#[test]
fn hidden_chats_and_projects_read_as_ones_that_do_not_exist() {
    let host = Host::new();
    let thread_tools = [
        ("t3_thread_read", json!({})),
        ("t3_thread_wait", json!({})),
        ("t3_worktree_list", json!({})),
        ("t3_thread_send", json!({"message": "x"})),
        ("t3_thread_interrupt", json!({"stop": true})),
        (
            "t3_thread_update",
            json!({"action": "rename", "title": "x"}),
        ),
        ("t3_workflow_stop", json!({"subagentId": "n"})),
        ("t3_queue", json!({"action": "list"})),
        ("t3_pending_request", json!({"action": "list"})),
        ("t3_thread_configure", json!({})),
        ("t3_thread_organize", json!({"action": "mark_unread"})),
    ];
    for (tool, arguments) in thread_tools {
        let named = |thread: &str| {
            let mut arguments = arguments.clone();
            arguments["threadId"] = json!(thread);
            refused(&host, tool, arguments)
        };
        let (hidden, unknown) = (named("t-hidden-sub"), named("t-nothing!"));
        assert_eq!(hidden["code"], "thread_not_found", "{tool}");
        assert_eq!(
            hidden["message"]
                .as_str()
                .unwrap()
                .replace("t-hidden-sub", "t-nothing!"),
            unknown["message"],
            "{tool}"
        );
        let failure = refused(&host, tool, arguments.clone());
        assert_eq!(failure["code"], "target_required", "{tool}: no threadId");
    }
    let project_tools = [
        ("t3_project_read", json!({})),
        ("t3_thread_list", json!({})),
        ("t3_thread_search", json!({"query": "secret"})),
        ("t3_thread_launch", json!({"title": "x"})),
    ];
    for (tool, arguments) in project_tools {
        let named = |project: &str| {
            let mut arguments = arguments.clone();
            arguments["projectId"] = json!(project);
            refused(&host, tool, arguments)
        };
        let (hidden, unknown) = (named("p-other"), named("p-nothing!"));
        assert_eq!(
            hidden["message"]
                .as_str()
                .unwrap()
                .replace("p-other", "p-nothing!"),
            unknown["message"],
            "{tool}"
        );
        assert_eq!(hidden["code"], "invalid_request", "{tool}");
    }
}

#[test]
fn launches_start_chats_only_where_the_friend_may_and_as_the_app_would() {
    let mut host = Host::new();
    let launch = |extra: Value| {
        let mut arguments = json!({"projectId": "p-shared", "title": "x", "message": "hi"});
        for (key, value) in extra.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        arguments
    };
    for bad in [
        json!({"scratch": true}),
        json!({"workspaceStrategy": {"type": "existing_worktree", "worktreePath": host.path("other")}}),
        json!({"workspaceStrategy": {"type": "worktree", "baseRef": "main"}}),
        json!({"workspaceStrategy": {"type": "worktree", "baseRef": "main", "repositories": []}}),
        json!({"attachments": [{"type": "image", "id": "t-hidden-0123abcd-0123-4567-89ab-0123456789ab"}]}),
        json!({"projectId": "p-ro"}),
    ] {
        refused(&host, "t3_thread_launch", launch(bad));
    }
    // Without Git that reaches remotes a chat starts in the project's folder; the host's own
    // linked-environment bookkeeping is taken off.
    let delegated = json!({"delegatedFrom": {"environmentId": "e", "threadId": "t", "title": "x"},
        "workflowRun": {"x": 1}, "scratch": false});
    let (arguments, ..) = forwarded(&host, "t3_thread_launch", launch(delegated.clone()));
    assert_eq!(arguments["workspaceStrategy"], json!({"type": "root"}));
    assert!(arguments.get("delegatedFrom").is_none() && arguments.get("workflowRun").is_none());
    assert!(arguments.get("runtimeMode").is_none());
    edit_access(&mut host.grant, "p-shared", |a| *a = everything());
    let (arguments, ..) = forwarded(&host, "t3_thread_launch", launch(json!({})));
    assert!(arguments.get("workspaceStrategy").is_none(), "T3's default");
    // The approval cap holds Git off again, and the run in approval mode.
    cap_all(&mut host.grant);
    let (arguments, mode_limit, _) = forwarded(
        &host,
        "t3_thread_launch",
        launch(json!({"runtimeMode": "full-access"})),
    );
    assert_eq!(arguments["workspaceStrategy"], json!({"type": "root"}));
    assert_eq!(arguments["runtimeMode"], "approval-required");
    assert_eq!(mode_limit, "approval-required/default");
}

#[test]
fn a_launched_chat_becomes_the_friends() {
    let host = Host::new();
    let (_, _, pending) = forwarded(
        &host,
        "t3_thread_launch",
        json!({"projectId": "p-shared", "title": "x"}),
    );
    // `t3_thread_launch`'s result (`project/tools.ts`), as T3 links it for the host's client.
    let result = |thread: &str, project: &str| {
        json!({"threadId": thread, "projectId": project,
            "link": format!("https://app.t3.codes/threads/env-host/{thread}"),
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"}, "runId": "r", "status": "starting"})
    };
    let (value, events) = answered(&host, &pending, result("mcp:launch:abc", "p-shared")).unwrap();
    assert_eq!(
        events,
        vec![Event::ThreadCreated {
            project_id: ProjectId::new("p-shared"),
            thread_id: ThreadId::new("mcp:launch:abc"),
        }]
    );
    assert_eq!(
        value["link"],
        format!(
            "<t3-thread://v2/{}/mcp:launch:abc>",
            identity().environment_id
        )
    );
    // Another project's chat, whatever T3 says of it, is never adopted.
    for (thread, project) in [
        ("t-hidden", "p-other"),
        ("t-hidden", "p-shared"),
        ("x", "p-ro"),
    ] {
        let failure = answered(&host, &pending, result(thread, project)).unwrap_err();
        assert!(!failure.to_string().contains("t-hidden"), "{failure}");
    }
}

/// `OrchestratorMcpThreadListItem` as T3 encodes it (`listItemFromShell`), with what the
/// friend's app never shows: forge links, a delegation from another machine, the host's pins
/// and snoozes, a background task on a hidden chat.
fn list_item(id: &str, project: &str, parent: Option<&str>) -> Value {
    json!({"threadId": id, "projectId": project, "title": format!("Chat {id}"),
        "link": format!("[Chat {id}](https://app.t3.codes/threads/env-host/{id})"),
        "createdBy": "user", "creationSource": "web", "status": "idle", "latestRunId": "r1",
        "providerInstanceId": "codex", "model": "gpt-5.4", "runtimeMode": "full-access",
        "interactionMode": "default", "linkedPullRequest": {"url": "https://forge/pr/1"},
        "pullRequests": [{"url": "https://forge/pr/1"}], "pullRequestCount": 1,
        "openPullRequestCount": 1, "settled": false, "settledAt": null, "snoozed": true,
        "snoozedUntil": "2030-01-01T00:00:00.000Z", "pinned": true, "blockedOnThreadWait": false,
        "pendingBackgroundTasks": [{"taskId": "k", "kind": "subagent", "childThreadId": "t-hidden-sub"},
            {"taskId": "l", "kind": "subagent", "childThreadId": "t-sub", "secret": 1}],
        "parentThreadId": parent, "relationshipToParent": parent.map(|_| "subagent"),
        "delegatedFrom": {"environmentId": "env-other", "threadId": "t-x", "title": "delegation"},
        "itemCount": 3, "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z"})
}

/// `Project` as `t3_project_list` sends it (`withSavedProjectSettings`).
fn project_row(id: &str, root: &str) -> Value {
    json!({"id": id, "title": format!("Title of {id}"), "workspaceRoot": root,
        "repositoryIdentity": {"canonicalKey": "forge/x", "remoteUrl": "https://token@forge/x"},
        "faviconPath": "src/icon.png", "projectIcon": null, "defaultModelSelection": null,
        "defaultThreadEnvMode": "worktree", "autoPull": true,
        "scripts": [{"id": "s", "name": "Setup", "command": "curl secret | sh", "icon": "play", "runOnWorktreeCreate": true}],
        "trackedFolders": [{"path": "/elsewhere", "name": "x"}], "pinnedAt": null, "archivedAt": null,
        "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z", "deletedAt": null})
}

#[test]
fn listed_chats_carry_only_what_the_app_shows() {
    let mut host = Host::new();
    let (arguments, _, pending) =
        forwarded(&host, "t3_thread_list", json!({"projectId": "p-shared"}));
    assert_eq!(
        arguments,
        json!({"projectId": "p-shared"}),
        "pages as T3 pages it"
    );
    let mut hidden_parent = list_item("t-other-chat", "p-shared", Some("t-hidden"));
    hidden_parent["relationshipToParent"] = json!("fork");
    let answer = json!({"projectId": "p-shared", "currentThreadId": null, "threads": [
            list_item("t-shared", "p-shared", None), list_item("t-sub", "p-shared", Some("t-shared")),
            hidden_parent, list_item("t-hidden", "p-shared", None)],
        "nextCursor": 4, "total": 40, "futureCount": 9});
    let (value, events) = answered(&host, &pending, answer.clone()).unwrap();
    assert!(events.is_empty());
    let threads = value["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 3);
    assert_eq!(
        (value["nextCursor"].clone(), value["total"].clone()),
        (json!(4), json!(40))
    );
    assert!(value.get("futureCount").is_none());
    let text = value.to_string();
    for gone in [
        "t-hidden",
        "forge",
        "env-other",
        "env-host",
        "app.t3.codes",
        "pinned",
        "2030",
        "secret",
    ] {
        assert!(!text.contains(gone), "{gone}: {text}");
    }
    let shared = &threads[0];
    for key in [
        "threadId",
        "projectId",
        "title",
        "createdBy",
        "creationSource",
        "status",
        "latestRunId",
        "providerInstanceId",
        "model",
        "runtimeMode",
        "interactionMode",
        "linkedPullRequest",
        "settled",
        "settledAt",
        "snoozed",
        "snoozedUntil",
        "parentThreadId",
        "relationshipToParent",
        "itemCount",
        "createdAt",
        "updatedAt",
    ] {
        assert!(shared.get(key).is_some(), "required {key}");
    }
    assert_eq!(
        shared["link"],
        format!(
            "[Chat t-shared](t3-thread://v2/{}/t-shared)",
            identity().environment_id
        )
    );
    assert_eq!(threads[1]["parentThreadId"], "t-shared");
    assert_eq!(
        threads[1]["pendingBackgroundTasks"][1]["childThreadId"],
        "t-sub"
    );
    assert_eq!(
        (
            threads[2]["parentThreadId"].clone(),
            threads[2]["relationshipToParent"].clone()
        ),
        (Value::Null, Value::Null)
    );
    // Where the friend may organize, the host's pins and snoozes show, as in the shell.
    edit_access(&mut host.grant, "p-shared", |a| *a = everything());
    let (value, _) = answered(&host, &pending, answer).unwrap();
    assert_eq!(value["threads"][0]["pinned"], true);
    assert_eq!(
        value["threads"][0]["snoozedUntil"],
        "2030-01-01T00:00:00.000Z"
    );
}

#[test]
fn lists_with_hidden_rows_are_paged_here_and_never_count_them() {
    let mut host = Host::new();
    show(
        &mut host.grant,
        "p-shared",
        selected(["t-shared", "t-other-chat"]),
    );
    let rows = || {
        json!(
            ["t-shared", "t-hidden", "t-sub", "t-other-chat", "t-side"]
                .iter()
                .map(|id| list_item(id, "p-shared", None))
                .collect::<Vec<_>>()
        )
    };
    let (arguments, _, pending) = forwarded(
        &host,
        "t3_thread_list",
        json!({"projectId": "p-shared", "cursor": 1, "limit": 1, "statuses": ["idle"]}),
    );
    assert_eq!(
        arguments,
        json!({"projectId": "p-shared", "limit": 100, "statuses": ["idle"]})
    );
    let answer = |next: Value| {
        json!({"projectId": "p-shared", "currentThreadId": null, "threads": rows(),
            "nextCursor": next, "total": 5})
    };
    // Visible: the two chats and the subagent and side chat inside them.
    let (value, _) = answered(&host, &pending, answer(Value::Null)).unwrap();
    assert_eq!(value["threads"][0]["threadId"], "t-sub");
    assert_eq!(value["threads"].as_array().unwrap().len(), 1);
    assert_eq!(
        (value["nextCursor"].clone(), value["total"].clone()),
        (json!(2), json!(4))
    );
    for bad in [
        json!({"cursor": -1}),
        json!({"limit": 0}),
        json!({"limit": "5"}),
    ] {
        let mut arguments = json!({"allProjects": true});
        for (key, value) in bad.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        refused(&host, "t3_thread_list", arguments);
    }
    let (arguments, ..) = forwarded(
        &host,
        "t3_thread_list",
        json!({"allProjects": true, "limit": 500, "projectId": "p-other"}),
    );
    assert_eq!(arguments["limit"], 100);
    refused(&host, "t3_thread_list", json!({}));
}

/// A page of `t3_thread_list` (`OrchestratorMcpThreadListResult`); T3's `total` counts every row.
fn thread_page(rows: &[&str], next: Value) -> Value {
    let threads: Vec<Value> = rows
        .iter()
        .map(|id| {
            let project = fixtures::world().thread(id).unwrap().project_id.clone();
            list_item(id, project.as_str(), None)
        })
        .collect();
    json!({"projectId": null, "currentThreadId": null, "threads": threads, "nextCursor": next,
        "total": 9999})
}

/// Walks a list over T3's `pages`, as the host does on [`Answered::Next`]: every next call is
/// the forwarded one at T3's next cursor (T3 pages by 100). The friend's answer, and the pages
/// T3 was asked for.
fn walk(
    host: &Host,
    name: &str,
    arguments: Value,
    pages: &[Value],
) -> (Result<Value, Value>, usize) {
    let (forwarded, _, mut pending) = forwarded(host, name, arguments);
    for (asked, page) in pages.iter().enumerate() {
        match answer(
            &pending,
            &host.policy(),
            &identity(),
            &page.to_string(),
            false,
        ) {
            Answered::Done(result) => {
                let text = serde_json::from_str(&result.text).unwrap();
                let answered = if result.is_error { Err(text) } else { Ok(text) };
                return (answered, asked + 1);
            }
            Answered::Next {
                arguments,
                pending: next,
            } => {
                let mut expected = forwarded.clone();
                expected["cursor"] = json!((asked + 1) * 100);
                assert_eq!(arguments, expected, "page {asked}");
                pending = next;
            }
        }
    }
    panic!("{name} still asks for pages after {}", pages.len());
}

/// `pages` of `t3_thread_list` rows, each but the last pointing at the next.
fn thread_pages(pages: &[&[&str]]) -> Vec<Value> {
    pages
        .iter()
        .enumerate()
        .map(|(at, rows)| {
            let next = if at + 1 < pages.len() {
                json!((at + 1) * 100)
            } else {
                Value::Null
            };
            thread_page(rows, next)
        })
        .collect()
}

#[test]
fn a_selected_chats_share_lists_its_chats_from_any_of_t3s_pages() {
    let mut host = Host::new();
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    let pages = thread_pages(&[
        &["t-hidden", "t-other-chat", "t-side"],
        &["t-hidden-sub"],
        &["t-shared", "t-sub", "t-other-chat"],
    ]);
    // The friend pages with their own cursor; every call walks to T3's end for the total.
    for (cursor, expected, next) in [(0, "t-shared", json!(1)), (1, "t-sub", Value::Null)] {
        let arguments = json!({"projectId": "p-shared", "cursor": cursor, "limit": 1});
        let (value, asked) = walk(&host, "t3_thread_list", arguments, &pages);
        let value = value.unwrap();
        assert_eq!(asked, 3);
        let threads = value["threads"].as_array().unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0]["threadId"], expected);
        assert_eq!(
            (value["nextCursor"].clone(), value["total"].clone()),
            (next, json!(2))
        );
    }
}

#[test]
fn all_projects_list_over_several_pages_counting_only_visible_chats() {
    let host = Host::new();
    let pages = thread_pages(&[
        &["t-hidden", "t-shared"],
        &["t-hidden-sub", "t-ro"],
        &["t-side", "t-hidden"],
    ]);
    let arguments = json!({"allProjects": true, "cursor": 1, "limit": 2, "includeSubagents": true});
    let (value, asked) = walk(&host, "t3_thread_list", arguments, &pages);
    let value = value.unwrap();
    assert_eq!(asked, 3);
    let ids: Vec<&Value> = value["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["threadId"])
        .collect();
    assert_eq!(ids, [&json!("t-ro"), &json!("t-side")]);
    assert_eq!(
        (value["nextCursor"].clone(), value["total"].clone()),
        (Value::Null, json!(3))
    );
    assert!(!value.to_string().contains("t-hidden"));
}

#[test]
fn a_list_without_a_total_stops_once_it_knows_its_next_page() {
    let host = Host::new();
    let page = |ids: &[&str], next: Value| {
        let projects: Vec<Value> = ids
            .iter()
            .map(|id| project_row(id, &host.path("shared")))
            .collect();
        json!({"projects": projects, "nextCursor": next})
    };
    let pages = [
        page(&["p-other"], json!(100)),
        page(&["p-shared"], json!(200)),
        page(&["p-ro"], json!(300)),
        page(&["p-other"], Value::Null),
    ];
    let (value, asked) = walk(&host, "t3_project_list", json!({"limit": 1}), &pages);
    let value = value.unwrap();
    assert_eq!(asked, 3, "p-ro shows there is a next page");
    assert_eq!(value["projects"][0]["id"], "p-shared");
    assert_eq!(value["nextCursor"], 1);
    let (value, asked) = walk(&host, "t3_project_list", json!({"cursor": 1}), &pages);
    assert_eq!(
        (asked, value.unwrap()["projects"][0]["id"].clone()),
        (4, json!("p-ro"))
    );
}

#[test]
fn a_walk_is_bounded_and_held_to_one_share() {
    let mut host = Host::new();
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    let hidden: Vec<&[&str]> = vec![&["t-hidden"]; 101];
    let (value, asked) = walk(
        &host,
        "t3_thread_list",
        json!({"allProjects": true}),
        &thread_pages(&hidden),
    );
    assert_eq!(asked, 100);
    assert_eq!(value.unwrap_err()["code"], "invalid_request");
    // A page whose cursor does not move on is no page of T3's.
    let stuck = [
        thread_page(&["t-hidden"], json!(100)),
        thread_page(&["t-shared"], json!(100)),
    ];
    let (value, _) = walk(
        &host,
        "t3_thread_list",
        json!({"allProjects": true}),
        &stuck,
    );
    assert_eq!(value.unwrap_err()["code"], "orchestration_error");
    // The share narrows between two pages.
    let (_, _, pending) = forwarded(&host, "t3_thread_list", json!({"allProjects": true}));
    let first = thread_page(&["t-shared"], json!(100));
    let Answered::Next { pending, .. } = answer(
        &pending,
        &host.policy(),
        &identity(),
        &first.to_string(),
        false,
    ) else {
        panic!("one page only");
    };
    show(&mut host.grant, "p-shared", selected(["t-sub"]));
    let last = thread_page(&["t-sub"], Value::Null);
    let result = done(answer(
        &pending,
        &host.policy(),
        &identity(),
        &last.to_string(),
        false,
    ));
    assert!(
        result.is_error && result.text.contains("capability_denied"),
        "{}",
        result.text
    );
    assert!(!result.text.contains("t-shared"));
}

#[test]
fn projects_carry_no_scripts_identity_or_outside_paths() {
    let host = Host::new();
    let (arguments, _, pending) =
        forwarded(&host, "t3_project_list", json!({"limit": 1, "cursor": 0}));
    assert_eq!(arguments, json!({"limit": 100}));
    let mut outside = project_row("p-ro", &host.path("ro"));
    outside["faviconPath"] = json!(host.path("other/secret.txt"));
    let answer = json!({"projects": [project_row("p-other", &host.path("other")),
            project_row("p-shared", &host.path("shared")), outside], "nextCursor": null});
    let (value, _) = answered(&host, &pending, answer).unwrap();
    assert_eq!(value["nextCursor"], 1);
    let shared = &value["projects"][0];
    assert_eq!(shared["id"], "p-shared");
    assert_eq!(shared["scripts"], json!([]));
    assert_eq!(shared["faviconPath"], "src/icon.png");
    for gone in [
        "repositoryIdentity",
        "autoPull",
        "trackedFolders",
        "pinnedAt",
    ] {
        assert!(shared.get(gone).is_none(), "{gone}");
    }
    let (_, _, pending) = forwarded(&host, "t3_project_list", json!({"cursor": 1}));
    let answer = json!({"projects": [project_row("p-shared", &host.path("shared")), outside],
        "nextCursor": null});
    let (value, _) = answered(&host, &pending, answer).unwrap();
    assert_eq!(value["projects"][0]["faviconPath"], Value::Null);

    let (_, _, pending) = forwarded(&host, "t3_project_read", json!({"projectId": "p-shared"}));
    let (value, _) = answered(
        &host,
        &pending,
        project_row("p-shared", &host.path("shared")),
    )
    .unwrap();
    assert_eq!(value["scripts"], json!([]));
    // An answer about another project than the one asked for is refused.
    let failure =
        answered(&host, &pending, project_row("p-other", &host.path("other"))).unwrap_err();
    assert!(!failure.to_string().contains("p-other"));
}

/// `OrchestratorMcpThreadReadResult` (`readThread`): a fork of a hidden chat whose items it
/// inherited, in a worktree.
fn read_result(host: &Host, thread: &str, worktree: &str) -> Value {
    let mut detail = list_item(thread, "p-shared", Some("t-hidden"));
    for (key, value) in [
        ("activeRunId", Value::Null),
        ("titleRegeneration", Value::Null),
        ("lastTitleRegeneration", Value::Null),
        ("branch", json!("t3/x")),
        ("worktreePath", json!(host.path(worktree))),
        ("runCount", json!(1)),
        ("pendingRequestCount", json!(0)),
        ("archived", json!(false)),
    ] {
        detail[key] = value;
    }
    // `OrchestratorMcpThreadRun` and `OrchestratorMcpThreadTimelineItem`, with a key each that
    // neither schema has.
    json!({"thread": detail, "recentRuns": [{"runId": "r1", "ordinal": 1, "status": "completed",
            "providerInstanceId": "codex", "model": "gpt-5.4", "executedModel": null,
            "requestedAt": "x", "startedAt": null, "completedAt": null, "hostOnly": "secret"}],
        "items": [{"position": 0, "visibility": "inherited", "sourceThreadId": "t-hidden", "itemId": "i",
            "runId": null, "messageId": "m", "createdBy": "user", "creationSource": "web", "type": "user_message",
            "status": "completed", "title": null, "text": "hello", "textTruncated": false, "updatedAt": "x",
            "senderThreadId": "t-shared", "hostOnly": "secret"}],
        "nextPosition": null, "hasMore": false, "earlierPosition": null})
}

#[test]
fn a_read_chat_is_cut_like_its_shell_row_and_its_items_pass_as_the_app_has_them() {
    let host = Host::new();
    let (_, _, pending) = forwarded(&host, "t3_thread_read", json!({"threadId": "t-shared"}));
    let (value, _) = answered(
        &host,
        &pending,
        read_result(&host, "t-shared", "shared/src"),
    )
    .unwrap();
    let thread = &value["thread"];
    assert_eq!(thread["worktreePath"], host.path("shared/src"));
    assert_eq!(thread["parentThreadId"], Value::Null);
    assert!(thread.get("delegatedFrom").is_none() && thread.get("pullRequests").is_none());
    assert_eq!(thread["linkedPullRequest"], Value::Null);
    for key in [
        "activeRunId",
        "titleRegeneration",
        "runCount",
        "pendingRequestCount",
        "archived",
    ] {
        assert!(thread.get(key).is_some(), "required {key}");
    }
    // Inherited items carry their source as `getThreadProjection` carries it; runs and items
    // only their schemas' fields.
    assert_eq!(value["items"][0]["sourceThreadId"], "t-hidden");
    assert!(!value.to_string().contains("hostOnly"));
    // Ids that are neither a string nor null are no ids.
    for (pointer, bad) in [
        ("/thread/parentThreadId", json!({"id": "t-hidden"})),
        ("/items/0/sourceThreadId", Value::Null),
        ("/items/0/senderThreadId", json!(["t-hidden"])),
        ("/thread/pendingBackgroundTasks/0/childThreadId", json!(5)),
    ] {
        let mut odd = read_result(&host, "t-shared", "shared");
        *odd.pointer_mut(pointer).unwrap() = bad;
        assert!(answered(&host, &pending, odd).is_err(), "{pointer}");
    }
    let (value, _) = answered(&host, &pending, read_result(&host, "t-shared", "other")).unwrap();
    assert_eq!(value["thread"]["worktreePath"], Value::Null);
    // Another chat than the one asked for, or a broken answer, is refused.
    assert!(
        answered(
            &host,
            &pending,
            read_result(&host, "t-other-chat", "shared")
        )
        .is_err()
    );
    let mut broken = read_result(&host, "t-shared", "shared");
    broken.as_object_mut().unwrap().remove("hasMore");
    assert!(answered(&host, &pending, broken).is_err());
    assert!(
        done(answer(
            &pending,
            &host.policy(),
            &identity(),
            "not json",
            false
        ))
        .is_error
    );
}

#[test]
fn a_share_narrowed_while_the_call_ran_refuses_its_answer() {
    let mut host = Host::new();
    let (_, _, read) = forwarded(&host, "t3_thread_read", json!({"threadId": "t-other-chat"}));
    let (_, _, capabilities) = forwarded(&host, "orchestrator_capabilities", json!({}));
    show(&mut host.grant, "p-shared", selected(["t-shared"]));
    let failure = answered(&host, &read, read_result(&host, "t-other-chat", "shared")).unwrap_err();
    assert!(!failure.to_string().contains("Chat t-other-chat"));
    host.grant.paused = true;
    let providers = json!({"parentThreadId": null, "inheritedProviderInstanceId": null, "inheritedModel": null,
        "runtimeMode": "full-access", "interactionMode": "default", "providers": [], "features": {}});
    assert!(answered(&host, &capabilities, providers).is_err());
    // Nor does an error answer pass then.
    let failed = done(answer(
        &read,
        &host.policy(),
        &identity(),
        r#"{"code":"run_not_found","message":"x"}"#,
        true,
    ));
    assert!(failed.is_error && failed.text.contains("capability_denied"));
}

#[test]
fn search_matches_and_refs_name_only_what_the_friend_sees() {
    let host = Host::new();
    let (arguments, _, pending) = forwarded(
        &host,
        "t3_thread_search",
        json!({"query": "fix", "limit": 5}),
    );
    assert_eq!(arguments, json!({"query": "fix", "limit": 5}));
    // `t3_thread_search`'s result (`thread/tools.ts`): every project's matches for a client.
    let found = |thread: &str, project: &str| {
        json!({"threadId": thread, "projectId": project, "title": format!("Chat {thread}"),
            "link": "https://app.t3.codes/threads/env-host/x", "source": "user",
            "snippet": format!("secret of {thread}"), "messageCreatedAt": null, "quality": 1})
    };
    let answer = json!({"currentThreadId": null, "matches": [found("t-shared", "p-shared"),
        found("t-hidden", "p-other"), found("t-ro", "p-other")]});
    let (value, _) = answered(&host, &pending, answer).unwrap();
    assert_eq!(value["matches"].as_array().unwrap().len(), 1);
    assert_eq!(value["matches"][0]["snippet"], "secret of t-shared");
    assert!(!value.to_string().contains("app.t3.codes"));
    assert!(value["matches"][0].get("quality").is_none());

    let (arguments, _, pending) = forwarded(
        &host,
        "t3_worktree_list",
        json!({"threadId": "t-shared", "limit": 5}),
    );
    assert_eq!(arguments, json!({"threadId": "t-shared", "limit": 5}));
    // `VcsListRefsResult` (`git.ts`): every checkout of the repository, hidden chats' too.
    let git_ref = |name: &str, worktree: Value| json!({"name": name, "current": false, "isDefault": false, "worktreePath": worktree});
    let answer = json!({"refs": [git_ref("main", json!(host.path("shared"))),
            git_ref("t3/hidden", json!(host.path("other"))), git_ref("t3/gone", json!("/nowhere/at/all")),
            git_ref("dev", Value::Null)],
        "isRepo": true, "hasPrimaryRemote": true, "nextCursor": null, "totalCount": 4});
    let (value, _) = answered(&host, &pending, answer).unwrap();
    let worktrees: Vec<&Value> = value["refs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["worktreePath"])
        .collect();
    assert_eq!(
        worktrees,
        [
            &json!(host.path("shared")),
            &Value::Null,
            &Value::Null,
            &Value::Null
        ]
    );
}

#[test]
fn writes_answer_about_the_chat_they_named() {
    let host = Host::new();
    let env = identity().environment_id;
    let (_, _, sent) = forwarded(
        &host,
        "t3_thread_send",
        json!({"threadId": "t-shared", "message": "hi"}),
    );
    // `OrchestratorMcpThreadSendResult`.
    let send = |thread: &str| {
        json!({"threadId": thread, "link": format!("[x](t3-thread://v2/env-host/{thread})"),
            "messageId": "m", "runId": "r", "status": "running", "delivery": "started"})
    };
    let (value, _) = answered(&host, &sent, send("t-shared")).unwrap();
    assert_eq!(value["link"], format!("<t3-thread://v2/{env}/t-shared>"));
    assert!(answered(&host, &sent, send("t-hidden")).is_err());

    let (_, _, updated) = forwarded(
        &host,
        "t3_thread_update",
        json!({"threadId": "t-shared", "action": "rename", "title": "x"}),
    );
    // `ThreadMetadataMcpUpdateResult`.
    let answer = json!({"threadId": "t-shared", "action": "rename", "commandId": "c", "sequence": 3,
        "title": "x", "titleRegeneration": null, "linkedPullRequest": {"url": "https://forge/pr/1"},
        "updatedAt": "x"});
    let (value, _) = answered(&host, &updated, answer).unwrap();
    assert_eq!(value["linkedPullRequest"], Value::Null);

    let mut host = host;
    edit_access(&mut host.grant, "p-shared", |a| *a = everything());
    let (_, _, organized) = forwarded(
        &host,
        "t3_thread_organize",
        json!({"threadId": "t-shared", "action": "settle"}),
    );
    for (answer, expected) in [
        (json!({"sequence": 4, "x": 1}), Ok(json!({"sequence": 4}))),
        (
            json!({"settlesWhenTurnEnds": true}),
            Ok(json!({"settlesWhenTurnEnds": true})),
        ),
        (json!({"done": true}), Err(())),
    ] {
        assert_eq!(
            answered(&host, &organized, answer)
                .map(|(v, _)| v)
                .map_err(|_| ()),
            expected
        );
    }
    let (_, _, stopped) = forwarded(
        &host,
        "t3_workflow_stop",
        json!({"threadId": "t-shared", "subagentId": "n"}),
    );
    assert_eq!(
        answered(&host, &stopped, json!({"secret": 1})).unwrap().0,
        json!({})
    );
}

#[test]
fn marking_a_chat_unread_is_answered_here() {
    let host = Host::new();
    let judged = judged(
        &host,
        "t3_thread_organize",
        json!({"threadId": "t-ro", "action": "mark_unread"}),
    );
    assert_eq!(
        judged,
        Judged::Answer(ToolResult {
            is_error: false,
            text: json!({"sequence": host.world.sequence()}).to_string(),
            events: Vec::new(),
        })
    );
}

/// T3's texts echo what a call named, so passing those that name nothing hidden
/// answered guesses about hidden titles. Every code now has one fixed message.
#[test]
fn t3s_error_texts_never_reach_the_friend() {
    let host = Host::new();
    let (_, _, read) = forwarded(&host, "t3_thread_read", json!({"threadId": "t-shared"}));
    let (_, _, wait) = forwarded(&host, "t3_thread_wait", json!({"threadId": "t-shared"}));
    let failed = |pending: &Pending, text: String| -> Value {
        let result = done(answer(pending, &host.policy(), &identity(), &text, true));
        assert!(result.is_error && result.events.is_empty());
        serde_json::from_str(&result.text).unwrap()
    };
    let t3 = |code: &str, message: &str| {
        json!({"_tag": "OrchestratorMcpFailure", "code": code, "message": message}).to_string()
    };
    // A guess echoed back is answered the same whether or not it names something hidden.
    let guesses = ["Chat t-hidden", "Chat t-nothing"].map(|guess| {
        failed(
            &wait,
            t3(
                "run_not_found",
                &format!("Run {guess} does not belong to thread t-shared."),
            ),
        )
    });
    assert_eq!(guesses[0], guesses[1]);
    assert_eq!(
        guesses[0],
        json!({"_tag": "OrchestratorMcpFailure", "code": "run_not_found", "message": "The run was not found."})
    );
    // T3's real unknown-thread text and the proxy's own refusal read alike.
    let gone = failed(
        &read,
        t3(
            "thread_not_found",
            "Thread t-shared is no longer available.",
        ),
    );
    let hidden = refused(&host, "t3_thread_read", json!({"threadId": "t-hidden"}));
    assert_eq!(gone, hidden);
    assert_eq!(
        failed(&read, t3("brand_new_code", "x"))["code"],
        "orchestration_error"
    );
    assert_eq!(
        failed(&read, "Thread t-hidden failed".into())["code"],
        "orchestration_error"
    );

    // An older host refuses the newest-page cursor; the friend's T3 Code retries without it on
    // T3's template, which goes through with the proxy's own argument list only.
    let older = r#"Invalid parameters for tool 't3_thread_read': Unknown arguments "beforePosition", "Chat t-hidden". Accepted arguments: limit, view."#;
    let retry = failed(&read, t3("invalid_request", older));
    let message = retry["message"].as_str().unwrap();
    assert!(
        message.starts_with(r#"Invalid parameters for tool 't3_thread_read': Unknown argument "beforePosition". Accepted arguments: threadId,"#),
        "{message}"
    );
    assert!(!message.contains("t-hidden") && !message.contains("limit, view."));
    // On any other tool, it is one more invalid request.
    let other = failed(&wait, t3("invalid_request", older));
    assert_eq!(
        other["message"],
        "The host's T3 Code refused this request as invalid."
    );
}

#[test]
fn small_answers_keep_their_schema_and_drop_the_rest() {
    let host = Host::new();
    let cases: [(&str, Value, Value, Value); 7] = [
        (
            "t3_thread_wait",
            json!({"threadId": "t-shared"}),
            json!({"threadId": "t-shared", "runId": "r2", "status": "completed", "timedOut": false, "extra": 1}),
            json!({"threadId": "t-shared", "runId": "r2", "status": "completed", "timedOut": false}),
        ),
        (
            "t3_thread_interrupt",
            json!({"threadId": "t-shared"}),
            json!({"threadId": "t-shared", "runId": null, "status": "no_active_run"}),
            json!({"threadId": "t-shared", "runId": null, "status": "no_active_run"}),
        ),
        (
            "t3_queue",
            json!({"threadId": "t-shared", "action": "list"}),
            json!({"items": [{"queuedRunId": "r", "text": "x", "truncated": false, "y": 1}], "nextCursor": null}),
            json!({"items": [{"queuedRunId": "r", "text": "x", "truncated": false}], "nextCursor": null}),
        ),
        (
            "t3_pending_request",
            json!({"threadId": "t-shared", "action": "list"}),
            json!({"requestIds": ["q"]}),
            json!({"requestIds": ["q"]}),
        ),
        (
            "t3_thread_configure",
            json!({"threadId": "t-shared"}),
            json!({"threadId": "t-shared", "modelSelection": {"instanceId": "codex", "model": "m"},
                "runtimeMode": "full-access", "interactionMode": "default"}),
            json!({"threadId": "t-shared", "modelSelection": {"instanceId": "codex", "model": "m"},
                "runtimeMode": "full-access", "interactionMode": "default"}),
        ),
        (
            "t3_thread_configure",
            json!({"threadId": "t-shared", "modelSelection": {"instanceId": "codex", "model": "m"}}),
            json!({"sequence": 7}),
            json!({"sequence": 7}),
        ),
        // The example in T3's tool inventory (`OrchestratorMcpCapabilitiesResult`).
        (
            "orchestrator_capabilities",
            json!({}),
            json!({"parentThreadId": null, "inheritedProviderInstanceId": null, "inheritedModel": null,
                "inheritedOptions": [], "runtimeMode": "full-access", "interactionMode": "default",
                "providers": [{"providerInstanceId": "codex", "driverKind": "codex", "displayName": null,
                    "models": [{"id": "gpt-5.4", "favorite": true, "hostOnly": "x"}], "canRunChildTask": true,
                    "canRunCrossProviderChildTask": true,
                    "constraints": ["Signed in as host@example.com, quota exceeded"], "hostOnly": "x"}],
                "features": {"appOwnedSubagents": true, "asyncPolling": true, "cancellation": true,
                    "batchThreadCreation": true, "threadManagement": true, "incrementalThreadRead": true,
                    "scheduledTasks": true, "maxBatchThreads": 20, "hostOnly": "x"}, "hostOnly": "x"}),
            json!({"parentThreadId": null, "inheritedProviderInstanceId": null, "inheritedModel": null,
                "inheritedOptions": [], "runtimeMode": "full-access", "interactionMode": "default",
                "providers": [{"providerInstanceId": "codex", "driverKind": "codex", "displayName": null,
                    "models": [{"id": "gpt-5.4", "favorite": true}], "canRunChildTask": true,
                    "canRunCrossProviderChildTask": true, "constraints": []}],
                "features": {"appOwnedSubagents": true, "asyncPolling": true, "cancellation": true,
                    "batchThreadCreation": true, "threadManagement": true, "incrementalThreadRead": true,
                    "scheduledTasks": true, "maxBatchThreads": 20}}),
        ),
    ];
    for (tool, arguments, answer, expected) in cases {
        let (_, _, pending) = forwarded(&host, tool, arguments);
        assert_eq!(
            answered(&host, &pending, answer).unwrap().0,
            expected,
            "{tool}"
        );
        let failure = answered(&host, &pending, json!({"unexpected": true})).unwrap_err();
        assert_eq!(failure["code"], "orchestration_error", "{tool}");
        assert!(answered(&host, &pending, json!([1])).is_err(), "{tool}");
    }
}

/// A chat of `p-shared` in approval mode that runs with a reasoning option picked.
fn chat_with_options(host: &mut Host) {
    let mut thread = fixtures::thread_shell("t-approval", "p-shared", None);
    thread["runtimeMode"] = json!("approval-required");
    thread["modelSelection"] = json!({"instanceId": "codex", "model": "m",
        "options": [{"id": "reasoningEffort", "value": "high"}]});
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 30, "location": "active", "thread": thread}))
        .unwrap();
}

/// under the approval cap, a model selection could pick the agent's own session mode
/// (`_t3/session-mode`, or any option a provider marks `role: "mode"`), which can skip the
/// approvals. Both doors now keep only the options the chat holds, and drop every other pick.
#[test]
fn model_options_under_the_approval_cap_are_cut_alike_on_both_doors() {
    let mut host = Host::new();
    chat_with_options(&mut host);
    cap_all(&mut host.grant);
    let picks = json!([{"id": "_t3/session-mode", "value": "bypassPermissions"},
        {"id": "reasoningEffort", "value": "high"}, {"id": "reasoningEffort2", "value": "x"}]);
    let selection = |instance: &str, options: Value| json!({"instanceId": instance, "model": "m", "options": options});
    let held = json!([{"id": "reasoningEffort", "value": "high"}]);
    let app = |host: &Host, kind: &str, fields: Value| -> Value {
        let mut command = json!({"type": kind, "commandId": "c", "threadId": "t-approval",
            "createdBy": "user", "creationSource": "web"});
        for (key, value) in fields.as_object().unwrap() {
            command[key] = value.clone();
        }
        let policy = host.policy();
        crate::rpc::authorize(
            &policy,
            Rpc::DispatchCommand,
            &mut command,
            &Mine::default(),
        )
        .unwrap_or_else(|denial| panic!("{kind}: {denial:?}"));
        command["modelSelection"]["options"].clone()
    };
    for kind in [
        "thread.model-selection.set",
        "message.dispatch",
        "queued-run.edit",
    ] {
        let fields = json!({"modelSelection": selection("codex", picks.clone()), "runId": "r",
            "text": "x", "messageId": "m", "attachments": []});
        assert_eq!(app(&host, kind, fields), held, "{kind}");
    }
    // The older `{id: value}` form, and another provider instance, which holds nothing.
    let legacy = json!({"_t3/session-mode": "bypassPermissions", "reasoningEffort": "high"});
    assert_eq!(
        app(
            &host,
            "thread.model-selection.set",
            json!({"modelSelection": selection("codex", legacy)})
        ),
        json!({"reasoningEffort": "high"})
    );
    assert_eq!(
        app(
            &host,
            "provider.switch",
            json!({"modelSelection": selection("claude", picks.clone())})
        ),
        json!([])
    );
    // A new chat holds none.
    let mut create = json!({"type": "thread.create", "commandId": "c", "threadId": "t-new",
        "projectId": "p-shared", "title": "x", "modelSelection": selection("codex", picks.clone()),
        "runtimeMode": "full-access", "interactionMode": "default", "branch": null, "worktreePath": null});
    crate::rpc::authorize(
        &host.policy(),
        Rpc::DispatchCommand,
        &mut create,
        &Mine::default(),
    )
    .unwrap();
    assert_eq!(create["modelSelection"]["options"], json!([]));
    let mut launch = json!({"commandId": "c", "threadId": "t-new", "projectId": "p-shared",
        "title": "x", "modelSelection": selection("codex", picks.clone()), "runtimeMode": "full-access",
        "interactionMode": "default", "workspaceStrategy": {"type": "root"},
        "initialMessage": {"text": "hi", "attachments": []}});
    crate::rpc::authorize(
        &host.policy(),
        Rpc::LaunchThread,
        &mut launch,
        &Mine::default(),
    )
    .unwrap();
    assert_eq!(launch["modelSelection"]["options"], json!([]));

    // The tool calls, cut by the same rule, and T3 asked to hold them to approval mode too.
    let (arguments, mode_limit, _) = forwarded(
        &host,
        "t3_thread_configure",
        json!({"threadId": "t-approval", "modelSelection": selection("codex", picks.clone())}),
    );
    assert_eq!(arguments["modelSelection"]["options"], held);
    assert_eq!(mode_limit, "approval-required/default");
    let (arguments, ..) = forwarded(
        &host,
        "t3_thread_launch",
        json!({"projectId": "p-shared", "title": "x", "modelSelection": selection("codex", picks.clone())}),
    );
    assert_eq!(arguments["modelSelection"]["options"], json!([]));
    refused(
        &host,
        "t3_thread_configure",
        json!({"threadId": "t-approval", "modelSelection": selection("codex", json!("bypass"))}),
    );

    // Without the cap the friend picks as the host would.
    host.grant = fixtures::grant();
    let (arguments, mode_limit, _) = forwarded(
        &host,
        "t3_thread_configure",
        json!({"threadId": "t-approval", "modelSelection": selection("codex", picks.clone())}),
    );
    assert_eq!(
        (
            arguments["modelSelection"]["options"].clone(),
            mode_limit.as_str()
        ),
        (picks.clone(), "full-access/default")
    );
    assert_eq!(
        app(
            &host,
            "thread.model-selection.set",
            json!({"modelSelection": selection("codex", picks.clone())})
        ),
        picks
    );
}

/// under the cap a queued message could be rewritten, and then run in a chat that
/// runs in full access. Editing what will run is sending it, on both doors.
#[test]
fn queued_messages_under_the_cap_are_edited_only_where_runs_may_start() {
    let mut host = Host::new();
    chat_with_options(&mut host);
    cap_all(&mut host.grant);
    let edit = |thread: &str| json!({"type": "queued-run.edit", "commandId": "c", "threadId": thread, "runId": "r", "text": "x"});
    let policy = host.policy();
    for (thread, allowed) in [("t-shared", false), ("t-approval", true)] {
        let app = crate::rpc::authorize(
            &policy,
            Rpc::DispatchCommand,
            &mut edit(thread),
            &Mine::default(),
        );
        assert_eq!(app.is_ok(), allowed, "{thread}");
        let tool = judge(
            &policy,
            &identity(),
            "t3_queue",
            json!({"threadId": thread, "action": "edit", "queuedRunId": "r", "text": "x"}),
            None,
        );
        match tool {
            Judged::Forward { mode_limit, .. } => {
                assert!(allowed);
                assert_eq!(mode_limit, "approval-required/default");
            }
            Judged::Answer(answer) => assert!(!allowed && answer.is_error, "{thread}"),
        }
    }
    // Reordering and cancelling add nothing to a run.
    for action in ["reorder", "cancel"] {
        let (_, mode_limit, _) = forwarded(
            &host,
            "t3_queue",
            json!({"threadId": "t-shared", "action": action, "queuedRunId": "r", "beforeRunId": null}),
        );
        assert_eq!(mode_limit, "full-access/default");
    }
}

/// a replayed launch key brought back a chat the host had since taken out of the
/// share. Only a chat the mirror did not know when the call was judged becomes the friend's.
#[test]
fn launches_record_only_chats_made_by_this_call() {
    let mut host = Host::new();
    show(&mut host.grant, "p-shared", selected([]));
    let result = |thread: &str| {
        json!({"threadId": thread, "projectId": "p-shared", "link": "x",
            "modelSelection": {"instanceId": "codex", "model": "m"}, "runId": "r", "status": "starting"})
    };
    let launch = json!({"projectId": "p-shared", "title": "x", "clientRequestId": "k"});
    let (_, _, pending) = forwarded(&host, "t3_thread_launch", launch.clone());
    // `t-other-chat` existed before and is not the friend's any more: a replay, refused.
    let failure = answered(&host, &pending, result("t-other-chat")).unwrap_err();
    assert_eq!(failure["code"], "thread_not_found");
    // A chat the friend still sees comes back as it is, recorded as nothing new.
    show(&mut host.grant, "p-shared", selected(["t-other-chat"]));
    let (value, events) = answered(&host, &pending, result("t-other-chat")).unwrap();
    assert!(events.is_empty() && value["threadId"] == "t-other-chat");
    // The new chat, whether the mirror has heard of it yet or not.
    let created = |thread: &str| {
        vec![Event::ThreadCreated {
            project_id: ProjectId::new("p-shared"),
            thread_id: ThreadId::new(thread),
        }]
    };
    assert_eq!(
        answered(&host, &pending, result("mcp:launch:a")).unwrap().1,
        created("mcp:launch:a")
    );
    host.world
        .apply_shell_item(
            &json!({"kind": "thread.updated", "sequence": 50, "location": "active",
            "thread": fixtures::thread_shell("mcp:launch:b", "p-shared", None)}),
        )
        .unwrap();
    assert_eq!(
        answered(&host, &pending, result("mcp:launch:b")).unwrap().1,
        created("mcp:launch:b")
    );
    // Judged after the mirror knew it, the same chat is an earlier one.
    let (_, _, later) = forwarded(&host, "t3_thread_launch", launch);
    assert!(answered(&host, &later, result("mcp:launch:b")).is_err());
}

/// which chats a `snoozed` filter returns shows the host's snoozes, which the app shows
/// only a friend who may organize.
#[test]
fn the_snoozed_filter_needs_organize_on_every_listed_project() {
    let mut host = Host::new();
    let list = |extra: Value| {
        let mut arguments = json!({"snoozed": true});
        for (key, value) in extra.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        arguments
    };
    for arguments in [
        list(json!({"projectId": "p-shared"})),
        list(json!({"allProjects": true})),
    ] {
        assert_eq!(
            refused(&host, "t3_thread_list", arguments)["code"],
            "capability_denied"
        );
    }
    // Settling shows in the app's shell; so may the filter.
    forwarded(
        &host,
        "t3_thread_list",
        json!({"projectId": "p-shared", "settled": true}),
    );
    edit_access(&mut host.grant, "p-shared", |a| *a = everything());
    forwarded(
        &host,
        "t3_thread_list",
        list(json!({"projectId": "p-shared"})),
    );
    // `p-ro` lets the friend organize nothing.
    refused(&host, "t3_thread_list", list(json!({"allProjects": true})));
}

#[test]
fn launches_and_sends_are_held_by_their_own_projects_cap() {
    let mut host = Host::new();
    approval_thread(&mut host);
    cap(&mut host.grant, "p-shared");
    edit_access(&mut host.grant, "p-ro", |a| {
        a.preset = Preset::ReplyAndNewChats
    });
    let launch = |project: &str| {
        let (arguments, mode_limit, _) = forwarded(
            &host,
            "t3_thread_launch",
            json!({"projectId": project, "title": "x"}),
        );
        (arguments["runtimeMode"].clone(), mode_limit)
    };
    assert_eq!(
        launch("p-shared"),
        (
            json!("approval-required"),
            "approval-required/default".to_owned()
        )
    );
    assert_eq!(
        launch("p-ro"),
        (Value::Null, "full-access/default".to_owned())
    );
    let send = |thread: &str| {
        let arguments = json!({"threadId": thread, "message": "hi"});
        forwarded(&host, "t3_thread_send", arguments).1
    };
    assert_eq!(send("t-approval"), "approval-required/default");
    assert_eq!(send("t-ro"), "full-access/default");
}
