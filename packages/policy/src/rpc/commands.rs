//! `orchestration.dispatchCommand`: one default-deny table over the client command union
//! (contracts `OrchestrationV2Command`). Unknown command types are refused.

use super::checks::{
    APPROVAL_REQUIRED, attachments, cap_model_options, cap_runtime_mode, creation_fields, held_run,
    malformed, message_context, new_chats, new_thread_id, object, opt_ref_name, opt_str_field,
    project_worktree, run_may_start, str_field, thread_with, visible_thread, workspace_strategy,
    writable_thread,
};
use super::fields::{keep, keep_context, keep_in, keep_model_selection};
use super::request::{Mine, Orphan};
use crate::grant::Cap;
use crate::ids::{ProjectId, ThreadId};
use crate::policy::{Denial, Policy};
use crate::sandbox::{RootKind, canonical_path};
use crate::scope::Scope;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandClass {
    /// Answered with success and never sent: a friend reading must not move the host's unread
    /// markers.
    Absorbed,
    /// Acts within a visible thread, with these fields besides [`COMMAND_FIELDS`]; needs `Reply`.
    Reply(&'static [&'static str]),
    /// Starts a new thread, with these fields besides [`COMMAND_FIELDS`]; needs
    /// `ReplyAndNewChats` on its project.
    NewChat(&'static [&'static str]),
    /// `thread.metadata.update`: renaming or moving the chat's branch/worktree needs `Reply`
    /// (moving also `GitLocal`), answering a usage limit `Reply` or `Organize` (see
    /// `update_metadata`).
    Metadata,
    /// The host's organisation of a visible thread, with these fields besides `type`,
    /// `commandId` and `threadId`; needs `Organize` on its project.
    Organize(&'static [&'static str]),
    /// Deleting a visible thread (and its side chats); needs `Delete` on its project.
    Delete(&'static [&'static str]),
    Blocked,
}

use CommandClass::*;

pub const COMMAND_TABLE: &[(&str, CommandClass)] = &[
    ("thread.visit", Absorbed),
    ("thread.mark-unread", Absorbed),
    (
        "message.dispatch",
        Reply(&[
            "createdBy",
            "creationSource",
            "messageId",
            "text",
            "context",
            "attachments",
            "titleSeed",
            "modelSelection",
            "sourcePlanRef",
            "idleCompaction",
            "freshContext",
            "restartContinuationOfRunId",
            "usageLimitContinuationOfRunId",
            "manualContinuationOfRunId",
            "steerFollowUpOfRunId",
            "steerFollowUpAfterRunOrdinal",
            "usageLimitRecoveryRequestId",
            "deliveryIntent",
            "explicitQueue",
            "dispatchMode",
        ]),
    ),
    ("thread.stop", Reply(&["reason", "stopDelegatedTasks"])),
    // Stops the chat's provider session (T3 checks it is the chat's), as stopping a run does.
    (
        "provider-session.detach",
        Reply(&["providerSessionId", "reason"]),
    ),
    // Prepares a failed run's workspace again: its new worktree, setup script and fetches.
    ("prepared-run.retry", Reply(&["runId"])),
    ("run.interrupt", Reply(&["runId", "reason", "holdQueue"])),
    ("subagent.stop", Reply(&["runId", "subagentId"])),
    (
        "queued-message.promote-to-steer",
        Reply(&["queuedRunId", "targetRunId"]),
    ),
    ("queue.resume", Reply(&[])),
    ("queued-run.start", Reply(&["runId"])),
    ("queued-run.reorder", Reply(&["runId", "beforeRunId"])),
    ("queued-run.cancel", Reply(&["runId"])),
    (
        "queued-run.edit",
        Reply(&["runId", "text", "context", "attachments", "modelSelection"]),
    ),
    (
        "runtime-request.respond",
        Reply(&[
            "requestId",
            "decision",
            "feedback",
            "answers",
            "attachmentsByQuestionId",
        ]),
    ),
    ("thread.user-input.dismiss", Reply(&["requestId"])),
    ("thread.runtime-mode.set", Reply(&["runtimeMode"])),
    ("thread.interaction-mode.set", Reply(&["interactionMode"])),
    ("thread.model-selection.set", Reply(&["modelSelection"])),
    ("provider.switch", Reply(&["modelSelection"])),
    ("thread.metadata.update", Metadata),
    (
        "checkpoint.rollback",
        Reply(&["scopeId", "checkpointId", "restoreFiles"]),
    ),
    (
        "thread.merge_back",
        Reply(&[
            "createdBy",
            "creationSource",
            "sourceThreadId",
            "targetThreadId",
            "sourcePoint",
            "createdAt",
        ]),
    ),
    (
        "thread.create",
        NewChat(&[
            "createdBy",
            "creationSource",
            "projectId",
            "title",
            "titleRenamed",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
            "branch",
            "worktreePath",
        ]),
    ),
    (
        "thread.fork",
        NewChat(&[
            "createdBy",
            "creationSource",
            "sourceThreadId",
            "targetThreadId",
            "sourcePoint",
            "title",
            "sideChat",
            "createdAt",
        ]),
    ),
    // The host's organisation of its sidebar, which the friend shares. Settling runs the
    // project's own settle scripts in the chat's worktree.
    ("thread.archive", Organize(&[])),
    ("thread.unarchive", Organize(&[])),
    (
        "thread.settle",
        Organize(&["expectedLatestRunId", "settledAt"]),
    ),
    ("thread.auto-settle", Organize(&["snapshotAt", "settledAt"])),
    (
        "thread.unsettle",
        Organize(&["reason", "restoreUnsettledAt"]),
    ),
    ("thread.snooze", Organize(&["snoozedUntil"])),
    ("thread.unsnooze", Organize(&["reason"])),
    ("thread.auto-settle.set", Organize(&["enabled"])),
    ("thread.pin", Organize(&["orderKey"])),
    ("thread.unpin", Organize(&[])),
    ("thread.tag.set", Organize(&["tag", "tagged"])),
    ("thread.pin.reorder", Organize(&["orderKey"])),
    ("thread.active.reorder", Organize(&["orderKey"])),
    // Cancels the thread's runs, closes its terminals and previews, and drops its attachments
    // and the host's automations bound to it. Its worktree goes too, uncommitted work and all,
    // where the host has T3 remove worktrees of deleted chats (`worktreeOnDelete`).
    ("thread.delete", Delete(&["onlyIfUnused"])),
    // Guest links, forge links and watches act with the host's accounts.
    ("thread.guest-share.close", Blocked),
    ("thread.guest-message.dismiss", Blocked),
    ("thread.pull-request.link", Blocked),
    ("thread.pull-request.unlink", Blocked),
    ("thread.pull-request-link.sync", Blocked),
    ("thread.pull-request.watch", Blocked),
    ("thread.pull-request.sync", Blocked),
    ("thread.issue.link", Blocked),
    ("thread.issue.unlink", Blocked),
    // Bookkeeping T3's own server and agents send.
    ("thread.title.regeneration.complete", Blocked),
    ("notification.delivery.accept", Blocked),
    ("prepared-run.release", Blocked),
    ("prepared-run.progress", Blocked),
    ("prepared-run.fail", Blocked),
    ("delegated_task.request", Blocked),
    ("delegated_task.wake-policy", Blocked),
    ("delegated_task.completion-delivery.acknowledge", Blocked),
    ("delegated_task.completion-delivery.dispose", Blocked),
    ("thread.created.record", Blocked),
];

pub fn command_class(command_type: &str) -> Option<CommandClass> {
    COMMAND_TABLE
        .iter()
        .find(|(t, _)| *t == command_type)
        .map(|(_, class)| *class)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CommandDecision {
    Forward {
        created: Option<(ProjectId, ThreadId)>,
    },
    /// `thread.delete`, with the worktree that only the deleted chats use.
    Delete {
        orphan: Option<Orphan>,
    },
    Absorb,
}

/// Fields every command carries.
const COMMAND_FIELDS: [&str; 3] = ["type", "commandId", "threadId"];

/// `thread.metadata.update` fields that rename the chat.
const TITLE_FIELDS: [&str; 2] = ["title", "regenerateTitle"];

/// `thread.metadata.update`'s answer to a usage limit (see `limit_recovery`).
const LIMIT_RECOVERY: &str = "limitRecovery";
/// `OrchestrationV2LimitRecoveryUpdate`.
const LIMIT_RECOVERY_FIELDS: [&str; 4] = ["runId", "resetAt", "autoResume", "snooze"];

/// `thread.metadata.update` fields that move the chat's branch or worktree, and with it the
/// sandbox: a worktree must be its project's. Not listed, so refused: `continuation` (a message
/// sent as an agent) and `linkedPullRequest` (the host's forge).
const WORKSPACE_FIELDS: [&str; 5] = [
    "branch",
    "worktreePath",
    "expectedBranch",
    "expectedWorktreePath",
    "expectedEmpty",
];

pub(crate) fn authorize_command(
    policy: &Policy,
    command: &mut Value,
    mine: &Mine,
) -> Result<CommandDecision, Denial> {
    object(command)?;
    str_field(command, "commandId")?;
    let kind = command["type"].as_str().ok_or_else(malformed)?.to_owned();
    let kind = kind.as_str();
    let class =
        command_class(kind).ok_or_else(|| Denial::unavailable(Scope::OrchestrationOperate))?;
    let forward = Ok(CommandDecision::Forward { created: None });
    if let Reply(fields) | NewChat(fields) = class {
        keep(command, &[&COMMAND_FIELDS[..], fields].concat());
        keep_model_selection(command);
        keep_context(command);
        let mode_fields = ["type", "workspaceStrategy", "targetRunId"];
        keep_in(command, "dispatchMode", &mode_fields);
    }
    match class {
        Blocked => Err(Denial::unavailable(Scope::OrchestrationOperate)),
        Absorbed => visible_thread(policy, command, "threadId").map(|_| CommandDecision::Absorb),
        NewChat(_) if kind == "thread.create" => create_thread(policy, command),
        NewChat(_) => fork_thread(policy, command),
        Metadata => update_metadata(policy, command, mine).and(forward),
        Organize(fields) => organize(policy, command, fields, Cap::Organize).and(forward),
        Delete(fields) => {
            organize(policy, command, fields, Cap::Delete)?;
            Ok(CommandDecision::Delete {
                orphan: orphan(policy, command),
            })
        }
        Reply(_) if kind == "thread.merge_back" => {
            creation_fields(command)?;
            let source = visible_thread(policy, command, "sourceThreadId")?;
            let target = writable_thread(policy, command, "targetThreadId")?;
            // The source's work lands in the target's run: held if either's project holds it.
            if source.chat.requires_approval || target.chat.requires_approval {
                held_run(policy, str_field(command, "targetThreadId")?)?;
            }
            forward
        }
        Reply(_) => {
            let access = writable_thread(policy, command, "threadId")?;
            let project = access.project_id;
            let thread = str_field(command, "threadId")?.to_owned();
            let thread = thread.as_str();
            // Commands that set what a run uses: under the cap, no provider option the chat
            // does not hold (see `cap_model_options`).
            if matches!(
                kind,
                "message.dispatch"
                    | "queued-run.edit"
                    | "thread.model-selection.set"
                    | "provider.switch"
            ) {
                let selection = command.get_mut("modelSelection");
                cap_model_options(policy, project, Some(thread), selection)?;
            }
            match kind {
                "message.dispatch" => dispatch_message(policy, command, thread, project)?,
                // A queued message runs as written: under the cap, rewriting it is sending it.
                // Reordering or cancelling queued messages adds no words to a run.
                "queued-run.edit" => {
                    attachments(policy, command.get("attachments"))?;
                    message_context(policy, thread_cwd(policy, thread)?, command.get("context"))?;
                    run_may_start(policy, thread)?;
                }
                "queue.resume" | "queued-run.start" | "queued-message.promote-to-steer" => {
                    run_may_start(policy, thread)?
                }
                // The policy can't tell the run's workspace: as for a run in a new worktree.
                "prepared-run.retry" => {
                    policy.require(project.as_str(), Cap::GitPush)?;
                    run_may_start(policy, thread)?
                }
                "runtime-request.respond" => {
                    // Approving the agent's actions is the host's call under the cap; answering
                    // its questions is not.
                    if access.chat.requires_approval && command.get("decision").is_some() {
                        return Err(Denial::approval_required());
                    }
                    for answer in command["attachmentsByQuestionId"]
                        .as_object()
                        .into_iter()
                        .flat_map(|m| m.values())
                    {
                        attachments(policy, Some(answer))?;
                    }
                }
                "thread.runtime-mode.set" => {
                    if access.chat.requires_approval && command["runtimeMode"] != APPROVAL_REQUIRED
                    {
                        return Err(Denial::approval_required());
                    }
                }
                "checkpoint.rollback" => {
                    if access.chat.requires_approval {
                        return Err(Denial::approval_required());
                    }
                    // Rewinds only the chat if `restoreFiles` is false. Otherwise (missing too)
                    // T3 also rewrites the worktree, the host's own edits included, without the
                    // agent.
                    if command["restoreFiles"] != false {
                        policy.require(project.as_str(), Cap::Files)?;
                    }
                }
                _ => {}
            }
            forward
        }
    }
}

fn thread_cwd<'a>(policy: &Policy<'a>, thread: &str) -> Result<&'a str, Denial> {
    policy.thread_cwd(thread).ok_or_else(Denial::not_shared)
}

/// The worktree a deletion leaves to no one: the chat's own (never a workspace), used by no
/// chat but the deleted one and its side chats, which T3 deletes with it. `onlyIfUnused` may
/// leave the chat in place, and its worktree with it.
fn orphan(policy: &Policy, command: &Value) -> Option<Orphan> {
    if command["onlyIfUnused"] == true {
        return None;
    }
    let id = command["threadId"].as_str()?;
    let worktree = policy.world.thread(id)?.worktree_path.as_deref()?;
    let (path, project, kind) = policy.sandbox().exclusive_root(worktree)?;
    if kind != RootKind::Worktree {
        return None;
    }
    let threads = policy
        .world
        .threads()
        .filter(|t| {
            t.id.as_str() == id
                || t.side_chat && t.inherits_from.as_ref().is_some_and(|p| p.as_str() == id)
        })
        .map(|t| t.id.clone())
        .collect();
    Some(Orphan {
        path,
        project: project.clone(),
        threads,
        lineage: policy.lineage(id).into_iter().map(ThreadId::new).collect(),
    })
}

/// A visible thread's organisation, with only the command's own `fields`.
fn organize(policy: &Policy, command: &Value, fields: &[&str], cap: Cap) -> Result<(), Denial> {
    let known = |k: &String| COMMAND_FIELDS.contains(&k.as_str()) || fields.contains(&k.as_str());
    if !object(command)?.keys().all(known) {
        return Err(Denial::unavailable(Scope::OrchestrationOperate));
    }
    thread_with(policy, command, "threadId", cap).map(|_| ())
}

fn update_metadata(policy: &Policy, command: &Value, mine: &Mine) -> Result<(), Denial> {
    let keys = object(command)?;
    let has = |fields: &[&str]| fields.iter().any(|f| keys.contains_key(*f));
    let known = |k: &String| {
        [
            &COMMAND_FIELDS[..],
            &TITLE_FIELDS,
            &WORKSPACE_FIELDS,
            &[LIMIT_RECOVERY],
        ]
        .iter()
        .any(|fields| fields.contains(&k.as_str()))
    };
    if !keys.keys().all(known) {
        return Err(Denial::unavailable(Scope::SourceControlWrite));
    }
    let access = visible_thread(policy, command, "threadId")?;
    let recovers = keys.contains_key(LIMIT_RECOVERY);
    if !recovers || has(&TITLE_FIELDS) || has(&WORKSPACE_FIELDS) {
        writable_thread(policy, command, "threadId")?;
    }
    if recovers {
        limit_recovery(policy, command)?;
    }
    if !has(&WORKSPACE_FIELDS) {
        return Ok(());
    }
    let project = access.project_id;
    policy.require(project.as_str(), Cap::GitLocal)?;
    for key in ["branch", "expectedBranch"] {
        opt_ref_name(command, key)?;
    }
    opt_str_field(command, "expectedWorktreePath")?;
    if command
        .get("expectedEmpty")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(malformed());
    }
    match opt_str_field(command, "worktreePath")? {
        None => Ok(()),
        Some(path) if mine_worktree(mine, project, path) => Ok(()),
        Some(path) => project_worktree(policy, project, path),
    }
}

/// The usage-limit banner's choices: resuming at the reset starts a run, as a reply would (and
/// under the approval cap only where a run may start); snoozing until then, or clearing the
/// recovery (which wakes a snooze it set), is the host's organisation of the chat.
fn limit_recovery(policy: &Policy, command: &Value) -> Result<(), Denial> {
    let recovery = &command[LIMIT_RECOVERY];
    if recovery.is_null() {
        return thread_with(policy, command, "threadId", Cap::Organize).map(|_| ());
    }
    let fields = object(recovery)?;
    let resume = recovery.get("autoResume");
    let snooze = recovery.get("snooze");
    if !fields
        .keys()
        .all(|k| LIMIT_RECOVERY_FIELDS.contains(&k.as_str()))
        || resume.is_none() && snooze.is_none()
        || [resume, snooze]
            .into_iter()
            .flatten()
            .any(|v| !v.is_boolean())
    {
        return Err(malformed());
    }
    if let Some(resume) = resume {
        writable_thread(policy, command, "threadId")?;
        if resume == true {
            run_may_start(policy, str_field(command, "threadId")?)?;
        }
    }
    if snooze.is_some() {
        thread_with(policy, command, "threadId", Cap::Organize)?;
    }
    Ok(())
}

/// A worktree T3 created on this socket's request from `project`'s repository.
fn mine_worktree(mine: &Mine, project: &ProjectId, path: &str) -> bool {
    canonical_path(path).is_some_and(|path| mine.worktrees.get(&path) == Some(project))
}

fn dispatch_message(
    policy: &Policy,
    command: &Value,
    thread: &str,
    project: &ProjectId,
) -> Result<(), Denial> {
    creation_fields(command)?;
    attachments(policy, command.get("attachments"))?;
    message_context(policy, thread_cwd(policy, thread)?, command.get("context"))?;
    if command.get("sourcePlanRef").is_some() {
        // Sending completes the plan.
        writable_thread(policy, &command["sourcePlanRef"], "threadId")?;
    }
    workspace_strategy(
        policy,
        project,
        command["dispatchMode"].get("workspaceStrategy"),
    )?;
    run_may_start(policy, thread)
}

fn create_thread(policy: &Policy, command: &mut Value) -> Result<CommandDecision, Denial> {
    creation_fields(command)?;
    let project = ProjectId::new(str_field(command, "projectId")?);
    new_chats(policy, &project)?;
    let thread = new_thread_id(policy, command, "threadId")?;
    cap_model_options(policy, &project, None, command.get_mut("modelSelection"))?;
    if let Some(worktree) = opt_str_field(command, "worktreePath")? {
        project_worktree(policy, &project, worktree)?;
    }
    opt_ref_name(command, "branch")?;
    cap_runtime_mode(policy, &project, None, command)?;
    Ok(CommandDecision::Forward {
        created: Some((project, thread)),
    })
}

fn fork_thread(policy: &Policy, command: &Value) -> Result<CommandDecision, Denial> {
    creation_fields(command)?;
    let source = visible_thread(policy, command, "sourceThreadId")?;
    new_chats(policy, source.project_id)?;
    let target = new_thread_id(policy, command, "targetThreadId")?;
    Ok(CommandDecision::Forward {
        created: Some((source.project_id.clone(), target)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::{cap, cap_all, edit_access, grant_with, project, selected};
    use crate::grant::{ChatScope, Grant, Preset};
    use crate::world::World;
    use serde_json::json;

    fn decide(grant: &Grant, world: &World, mut command: Value) -> Result<CommandDecision, Denial> {
        authorize_command(&Policy::new(grant, world), &mut command, &Mine::default())
    }

    fn message(thread: &str) -> Value {
        json!({"type": "message.dispatch", "commandId": "c1", "createdBy": "user", "creationSource": "web",
            "threadId": thread, "messageId": "m1", "text": "hi", "attachments": [], "dispatchMode": {"type": "start_immediately"}})
    }

    fn create(thread: &str, project: &str) -> Value {
        json!({"type": "thread.create", "commandId": "c2", "threadId": thread, "projectId": project, "title": "New",
            "modelSelection": {}, "runtimeMode": "full-access", "interactionMode": "default", "branch": null, "worktreePath": null,
            "createdBy": "user", "creationSource": "web"})
    }

    #[test]
    fn table_has_unique_types() {
        let mut seen = std::collections::HashSet::new();
        for (t, _) in COMMAND_TABLE {
            assert!(seen.insert(t), "{t}");
        }
    }

    #[test]
    fn unknown_and_malformed_commands_are_refused() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        for bad in [
            json!({"type": "thread.newThing", "commandId": "c", "threadId": "t-shared"}),
            json!({"type": "thread.visit", "threadId": "t-shared"}),
            json!({"commandId": "c", "threadId": "t-shared"}),
            json!("thread.visit"),
            json!({"type": "thread.guest-share.open", "commandId": "c", "threadId": "t-shared"}),
        ] {
            assert!(decide(&grant, &world, bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn visits_are_absorbed_only_for_visible_threads() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let visit = |t: &str| json!({"type": "thread.visit", "commandId": "c", "threadId": t, "visitedAt": "x"});
        assert_eq!(
            decide(&grant, &world, visit("t-shared")),
            Ok(CommandDecision::Absorb)
        );
        assert_eq!(
            decide(&grant, &world, visit("t-ro")),
            Ok(CommandDecision::Absorb)
        );
        assert!(decide(&grant, &world, visit("t-hidden")).is_err());
        let unread = json!({"type": "thread.mark-unread", "commandId": "c", "threadId": "t-sub"});
        assert_eq!(decide(&grant, &world, unread), Ok(CommandDecision::Absorb));
    }

    #[test]
    fn messages_need_reply_on_a_visible_thread() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        assert!(decide(&grant, &world, message("t-shared")).is_ok());
        assert!(
            decide(&grant, &world, message("t-sub")).is_ok(),
            "subagent of a shared chat"
        );
        assert_eq!(
            decide(&grant, &world, message("t-ro")),
            Err(Denial::read_only())
        );
        assert_eq!(
            decide(&grant, &world, message("t-hidden")),
            Err(Denial::not_shared())
        );
        assert_eq!(
            decide(&grant, &world, message("t-unknown")),
            Err(Denial::not_shared())
        );
        assert!(decide(&grant, &world, message(" t-shared")).is_err());
    }

    #[test]
    fn implementing_a_plan_needs_reply_on_the_plans_chat() {
        // Forever share: every chat, read-only. Session: `t-shared` and `t-sub`, reply.
        let grant = grant_with([("p-shared", project(Preset::ReadOnly, ChatScope::All))]).join(
            grant_with([("p-shared", project(Preset::Reply, selected(["t-shared"])))]),
        );
        let world = fixtures::world();
        let implement = |plan: &str| {
            let mut m = message("t-shared");
            m["sourcePlanRef"] = json!({"threadId": plan, "planId": "p"});
            decide(&grant, &world, m)
        };
        assert_eq!(implement("t-other-chat"), Err(Denial::read_only()));
        assert!(implement("t-sub").is_ok());
    }

    #[test]
    fn messages_cannot_impersonate_the_server_or_reach_hidden_data() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        let hidden_image = json!([{"type": "image", "id": format!("t-hidden-{uuid}")}]);
        let context = |records: Value| json!({"version": 1, "records": records});
        let mutations = [
            ("createdBy", json!("agent")),
            ("creationSource", json!("server")),
            (
                "sourcePlanRef",
                json!({"threadId": "t-hidden", "planId": "p"}),
            ),
            ("attachments", hidden_image),
            (
                "context",
                context(json!([{"kind": "thread", "threadId": "t-hidden"}])),
            ),
            (
                "context",
                context(json!([{"kind": "response", "subagents": [{"threadId": "t-hidden-sub"}]}])),
            ),
            (
                "context",
                context(json!([{"kind": "environment", "environmentId": "e"}])),
            ),
            ("context", json!({"version": 1, "guest": {}, "records": []})),
            (
                "context",
                context(json!([{"kind": "mention", "path": "/etc/passwd"}])),
            ),
            (
                "context",
                context(json!([{"kind": "mention", "path": "~/.ssh/id_ed25519"}])),
            ),
            (
                "dispatchMode",
                json!({"type": "defer_start", "workspaceStrategy": {"type": "existing_worktree", "worktreePath": "/"}}),
            ),
        ];
        for (key, value) in mutations {
            let mut m = message("t-shared");
            m[key] = value;
            assert!(decide(&grant, &world, m.clone()).is_err(), "{m}");
        }
        let mut ok = message("t-shared");
        ok["attachments"] = json!([{"type": "image", "id": format!("t-shared-{uuid}")}, {"type": "file", "id": format!("pending-{uuid}")}]);
        ok["context"] = json!({"version": 1, "records": [{"kind": "thread", "threadId": "t-other-chat"}, {"kind": "skill", "name": "s"}]});
        ok["sourcePlanRef"] = json!({"threadId": "t-shared", "planId": "p"});
        ok["idleCompaction"] = json!({});
        assert!(decide(&grant, &world, ok).is_ok());
    }

    /// What only T3's server sets, and what T3 adds before it is reviewed here, is dropped.
    #[test]
    fn only_known_fields_reach_t3() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let check = |sent: Value, extra: &[&str]| {
            let mut command = sent.clone();
            for key in extra {
                command[*key] = json!({"mcpServers": {"off": true}});
            }
            authorize_command(&policy, &mut command, &Mine::default()).unwrap();
            assert_eq!(command, sent);
        };
        check(
            create("t-fresh", "p-shared"),
            &[
                "toolOverrides",
                "workflowRun",
                "linkOrigin",
                "delegatedFrom",
                "importedNativeThread",
                "initialMessage",
                "addedLater",
            ],
        );
        check(
            message("t-shared"),
            &[
                "notification",
                "guestMessageId",
                "scheduledTaskId",
                "senderThreadId",
                "linkedSender",
                "delegatedCompletion",
                "outputSchema",
                "addedLater",
            ],
        );
        let stop = json!({"type": "thread.stop", "commandId": "c", "threadId": "t-shared"});
        check(stop, &["addedLater"]);

        let mut nested = message("t-shared");
        nested["modelSelection"] = json!({"instanceId": "codex", "model": "m"});
        nested["context"] = json!({"version": 1, "records": []});
        let sent = nested.clone();
        for key in ["modelSelection", "context", "dispatchMode"] {
            nested[key]["addedLater"] = json!(true);
        }
        authorize_command(&policy, &mut nested, &Mine::default()).unwrap();
        assert_eq!(nested, sent);

        let overrides = json!({"type": "thread.tool-overrides.set", "commandId": "c",
            "threadId": "t-shared", "toolOverrides": {}});
        assert!(decide(&grant, &world, overrides).is_err());
    }

    #[test]
    fn creating_needs_new_chats_and_a_fresh_id() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        assert_eq!(
            decide(&grant, &world, create("t-fresh", "p-shared")),
            Ok(CommandDecision::Forward {
                created: Some((ProjectId::new("p-shared"), ThreadId::new("t-fresh")))
            })
        );
        assert_eq!(
            decide(&grant, &world, create("t-fresh", "p-ro")),
            Err(Denial::no_new_chats())
        );
        assert_eq!(
            decide(&grant, &world, create("t-fresh", "p-other")),
            Err(Denial::not_shared())
        );
        // Reusing an existing id, hidden or not, would adopt that thread.
        assert!(decide(&grant, &world, create("t-hidden", "p-shared")).is_err());
        assert!(decide(&grant, &world, create("t-shared", "p-shared")).is_err());
        let mut escaping = create("t-fresh", "p-shared");
        escaping["worktreePath"] = json!("/");
        assert!(decide(&grant, &world, escaping).is_err());
    }

    #[test]
    fn reply_preset_cannot_create_or_fork() {
        let mut grant = fixtures::grant();
        edit_access(&mut grant, "p-shared", |a| a.preset = Preset::Reply);
        let world = fixtures::world();
        assert_eq!(
            decide(&grant, &world, create("t-fresh", "p-shared")),
            Err(Denial::no_new_chats())
        );
        let fork = json!({"type": "thread.fork", "commandId": "c", "sourceThreadId": "t-shared", "targetThreadId": "t-f", "sourcePoint": {"type": "latest_stable"}});
        assert_eq!(decide(&grant, &world, fork), Err(Denial::no_new_chats()));
    }

    #[test]
    fn forks_need_a_visible_source_and_record_the_target() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let fork = |source: &str, target: &str| json!({"type": "thread.fork", "commandId": "c", "sourceThreadId": source, "targetThreadId": target, "sourcePoint": {"type": "latest_stable"}});
        assert_eq!(
            decide(&grant, &world, fork("t-shared", "t-f")),
            Ok(CommandDecision::Forward {
                created: Some((ProjectId::new("p-shared"), ThreadId::new("t-f")))
            })
        );
        assert!(decide(&grant, &world, fork("t-hidden", "t-f")).is_err());
        assert!(decide(&grant, &world, fork("t-shared", "t-hidden")).is_err());
        let merge = json!({"type": "thread.merge_back", "commandId": "c", "sourceThreadId": "t-hidden", "targetThreadId": "t-shared", "sourcePoint": {"type": "latest_stable"}});
        assert!(decide(&grant, &world, merge).is_err());
    }

    #[test]
    fn host_organisation_and_server_bookkeeping_are_blocked() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        for (kind, class) in COMMAND_TABLE {
            if *class == Blocked {
                let cmd = json!({"type": kind, "commandId": "c", "threadId": "t-shared"});
                assert!(decide(&grant, &world, cmd).is_err(), "{kind}");
            }
        }
    }

    #[test]
    fn metadata_update_may_only_rename() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let rename = json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared", "title": "x"});
        assert!(decide(&grant, &world, rename).is_ok());
        for key in [
            "worktreePath",
            "branch",
            "continuation",
            "linkedPullRequest",
        ] {
            let mut cmd =
                json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared"});
            cmd[key] = json!("/");
            assert!(decide(&grant, &world, cmd).is_err(), "{key}");
        }
    }

    #[test]
    fn approval_cap_forces_and_holds_approval_mode() {
        let mut grant = fixtures::grant();
        cap_all(&mut grant);
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        let mut cmd = create("t-fresh", "p-shared");
        authorize_command(&policy, &mut cmd, &Mine::default()).unwrap();
        assert_eq!(cmd["runtimeMode"], APPROVAL_REQUIRED);

        // Fixture threads run in full access: no friend-started run there under the cap.
        assert_eq!(
            decide(&grant, &world, message("t-shared")),
            Err(Denial::approval_required())
        );
        let escalate = json!({"type": "thread.runtime-mode.set", "commandId": "c", "threadId": "t-shared", "runtimeMode": "full-access"});
        assert_eq!(
            decide(&grant, &world, escalate),
            Err(Denial::approval_required())
        );
        let lower = json!({"type": "thread.runtime-mode.set", "commandId": "c", "threadId": "t-shared", "runtimeMode": APPROVAL_REQUIRED});
        assert!(decide(&grant, &world, lower).is_ok());
        let approve = json!({"type": "runtime-request.respond", "commandId": "c", "threadId": "t-shared", "requestId": "r", "decision": "accept"});
        assert_eq!(
            decide(&grant, &world, approve),
            Err(Denial::approval_required())
        );
        let answer = json!({"type": "runtime-request.respond", "commandId": "c", "threadId": "t-shared", "requestId": "r", "answers": {}});
        assert!(decide(&grant, &world, answer).is_ok());
        let rollback = json!({"type": "checkpoint.rollback", "commandId": "c", "threadId": "t-shared", "scopeId": "s", "checkpointId": "k"});
        assert!(decide(&grant, &world, rollback).is_err());
        let stop = json!({"type": "thread.stop", "commandId": "c", "threadId": "t-shared"});
        assert!(
            decide(&grant, &world, stop).is_ok(),
            "stopping is always fine"
        );
    }

    #[test]
    fn reverting_files_needs_edit_files_and_rewinding_the_chat_only_reply() {
        let world = fixtures::world();
        // With `restoreFiles` missing, true and false.
        let rollbacks = |grant: &Grant| {
            [None, Some(true), Some(false)].map(|restore_files| {
                let mut cmd = json!({"type": "checkpoint.rollback", "commandId": "c",
                    "threadId": "t-shared", "scopeId": "s", "checkpointId": "k"});
                if let Some(restore_files) = restore_files {
                    cmd["restoreFiles"] = json!(restore_files);
                }
                decide(grant, &world, cmd)
            })
        };
        let allowed = || Ok(CommandDecision::Forward { created: None });
        let no_files = || Err(Denial::capability(Cap::Files));

        let mut grant = grant_with([("p-shared", project(Preset::Reply, ChatScope::All))]);
        assert_eq!(rollbacks(&grant), [no_files(), no_files(), allowed()]);

        edit_access(&mut grant, "p-shared", |a| a.files = true);
        assert_eq!(rollbacks(&grant), [(); 3].map(|_| allowed()));

        let mut capped = grant.clone();
        cap(&mut capped, "p-shared");
        assert_eq!(
            rollbacks(&capped),
            [(); 3].map(|_| Err(Denial::approval_required()))
        );

        edit_access(&mut grant, "p-shared", |a| a.preset = Preset::ReadOnly);
        assert_eq!(rollbacks(&grant), [(); 3].map(|_| Err(Denial::read_only())));
    }

    #[test]
    fn the_approval_cap_holds_only_the_projects_it_covers() {
        // `p-shared` capped, `p-ro` free with new chats, in one grant.
        let mut grant = fixtures::grant();
        cap(&mut grant, "p-shared");
        edit_access(&mut grant, "p-ro", |a| a.preset = Preset::ReplyAndNewChats);
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        let created = |project: &str| {
            let mut cmd = create("t-fresh", project);
            authorize_command(&policy, &mut cmd, &Mine::default()).unwrap();
            cmd["runtimeMode"].clone()
        };
        assert_eq!(created("p-shared"), APPROVAL_REQUIRED);
        assert_eq!(created("p-ro"), "full-access");
        let in_thread = |thread: &str, fields: Value| {
            let mut cmd = json!({"commandId": "c", "threadId": thread});
            cmd.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            decide(&grant, &world, cmd)
        };
        for fields in [
            json!({"type": "message.dispatch", "createdBy": "user", "creationSource": "web",
                "messageId": "m1", "text": "hi", "attachments": [], "dispatchMode": {"type": "start_immediately"}}),
            json!({"type": "thread.runtime-mode.set", "runtimeMode": "full-access"}),
            json!({"type": "runtime-request.respond", "requestId": "r", "decision": "accept"}),
            json!({"type": "checkpoint.rollback", "scopeId": "s", "checkpointId": "k", "restoreFiles": false}),
        ] {
            assert_eq!(
                in_thread("t-shared", fields.clone()),
                Err(Denial::approval_required()),
                "{fields}"
            );
            assert!(in_thread("t-ro", fields.clone()).is_ok(), "{fields}");
        }
        // Merging work back is held where either chat's project is.
        let merge = |source: &str, target: &str| {
            json!({"type": "thread.merge_back", "commandId": "c",
            "sourceThreadId": source, "targetThreadId": target, "sourcePoint": {"type": "latest_stable"},
            "createdBy": "user", "creationSource": "web"})
        };
        assert!(decide(&grant, &world, merge("t-ro", "t-ro")).is_ok());
        for (source, target) in [("t-shared", "t-ro"), ("t-ro", "t-shared")] {
            assert_eq!(
                decide(&grant, &world, merge(source, target)),
                Err(Denial::approval_required()),
                "{source} → {target}"
            );
        }
    }

    /// "Chat & new chats" over no selected chats (only the ones they start), approval required:
    /// alone, and joined with a cap-free read-only share of no chats.
    #[test]
    fn approval_cap_holds_a_share_of_no_chats_but_the_ones_they_start() {
        use crate::grant::test_support::{grant_with, selected};
        use crate::grant::{ProjectAccess, ProjectGrant};
        let level = |preset| ProjectAccess {
            preset,
            ..ProjectAccess::default()
        };
        let new_chats = ProjectGrant::new(level(Preset::ReplyAndNewChats), true, selected([]));
        let read_only = ProjectGrant::new(level(Preset::ReadOnly), false, selected([]));
        let world = fixtures::world();
        for grant in [
            grant_with([("p-shared", new_chats.clone())]),
            grant_with([("p-shared", read_only)]).join(grant_with([("p-shared", new_chats)])),
        ] {
            assert!(grant.new_chat_requires_approval("p-shared"));
            let mut cmd = create("t-fresh", "p-shared");
            let policy = Policy::new(&grant, &world);
            authorize_command(&policy, &mut cmd, &Mine::default()).unwrap();
            assert_eq!(cmd["runtimeMode"], APPROVAL_REQUIRED, "{grant:?}");
        }
    }

    #[test]
    fn approval_cap_allows_runs_on_approval_threads() {
        let mut grant = fixtures::grant();
        cap_all(&mut grant);
        let mut world = fixtures::world();
        let mut shell = fixtures::thread_shell("t-shared", "p-shared", None);
        shell["runtimeMode"] = json!(APPROVAL_REQUIRED);
        world.apply_shell_item(&json!({"kind": "thread.updated", "sequence": 20, "location": "active", "thread": shell})).unwrap();
        assert!(decide(&grant, &world, message("t-shared")).is_ok());
    }

    /// Forever share: every chat, read-only. Session: one chat, reply, free of the cap. The
    /// friend replies in that chat only; the rest stays read-only, and the cap stays on it.
    #[test]
    fn a_session_on_one_chat_lets_them_reply_there_only() {
        use crate::grant::ChatScope;
        use crate::grant::test_support::{grant_with, project, selected};
        let world = fixtures::world();
        let read_only = || grant_with([("p-shared", project(Preset::ReadOnly, ChatScope::All))]);
        let reply_on = |chats| grant_with([("p-shared", project(Preset::Reply, chats))]);
        for grant in [
            read_only().join(reply_on(selected(["t-shared"]))),
            reply_on(selected(["t-shared"])).join(read_only()),
        ] {
            assert!(decide(&grant, &world, message("t-shared")).is_ok());
            assert!(
                decide(&grant, &world, message("t-sub")).is_ok(),
                "nested in it"
            );
            assert_eq!(
                decide(&grant, &world, message("t-other-chat")),
                Err(Denial::read_only())
            );
            assert_eq!(
                decide(&grant, &world, create("t-fresh", "p-shared")),
                Err(Denial::no_new_chats())
            );
        }
    }
}
