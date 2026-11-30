//! Field checks shared by the RPC and command rules.

use crate::git::valid_ref_name;
use crate::grant::{Cap, Preset};
use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::policy::{Denial, Policy, ThreadAccess};
use crate::scope::Scope;
use serde_json::Value;

/// T3's `PROVIDER_SEND_TURN_MAX_ATTACHMENTS`.
const MAX_ATTACHMENTS: usize = 100;
/// T3's `COMPOSER_CONTEXT_MAX_RECORDS`.
const MAX_CONTEXT_RECORDS: usize = 200;

pub(crate) fn malformed() -> Denial {
    Denial::new(Scope::OrchestrationRead, "The request is malformed.")
}

/// A required id or path field, in the form T3 decodes it to.
pub(crate) fn str_field<'v>(payload: &'v Value, key: &str) -> Result<&'v str, Denial> {
    payload[key]
        .as_str()
        .filter(|s| is_canonical(s))
        .ok_or_else(malformed)
}

/// An optional one: absent or null is `None`, anything else must be well formed.
pub(crate) fn opt_str_field<'v>(payload: &'v Value, key: &str) -> Result<Option<&'v str>, Denial> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => str_field(payload, key).map(Some),
    }
}

/// A branch or ref name, as Git takes it and never as an option or revision syntax.
pub(crate) fn ref_name<'v>(payload: &'v Value, key: &str) -> Result<&'v str, Denial> {
    let name = str_field(payload, key)?;
    if valid_ref_name(name) {
        Ok(name)
    } else {
        Err(Denial::new(
            Scope::SourceControlWrite,
            "That is not a branch name Git takes.",
        ))
    }
}

/// An optional one: absent or null is `None`.
pub(crate) fn opt_ref_name<'v>(payload: &'v Value, key: &str) -> Result<Option<&'v str>, Denial> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => ref_name(payload, key).map(Some),
    }
}

pub(crate) fn object(payload: &Value) -> Result<&serde_json::Map<String, Value>, Denial> {
    payload.as_object().ok_or_else(malformed)
}

pub(crate) fn visible_thread<'a>(
    policy: &Policy<'a>,
    payload: &Value,
    key: &str,
) -> Result<ThreadAccess<'a>, Denial> {
    policy
        .thread(str_field(payload, key)?)
        .ok_or_else(Denial::not_shared)
}

pub(crate) fn writable_thread<'a>(
    policy: &Policy<'a>,
    payload: &Value,
    key: &str,
) -> Result<ThreadAccess<'a>, Denial> {
    let access = visible_thread(policy, payload, key)?;
    if !writable(&access) {
        return Err(Denial::read_only());
    }
    Ok(access)
}

/// Whether the friend may write to the chat: reply in it, change it.
pub(crate) fn writable(access: &ThreadAccess) -> bool {
    access.chat.access.preset >= Preset::Reply
}

/// A visible thread `cap` is in force on.
pub(crate) fn thread_with<'a>(
    policy: &Policy<'a>,
    payload: &Value,
    key: &str,
    cap: Cap,
) -> Result<ThreadAccess<'a>, Denial> {
    let access = visible_thread(policy, payload, key)?;
    policy.require_on(&access, cap)?;
    Ok(access)
}

/// A shared project the friend may start chats in.
pub(crate) fn new_chats(policy: &Policy, project: &ProjectId) -> Result<(), Denial> {
    let (_, grant) = policy
        .project(project.as_str())
        .ok_or_else(Denial::not_shared)?;
    if grant.most().preset < Preset::ReplyAndNewChats {
        return Err(Denial::no_new_chats());
    }
    Ok(())
}

/// An id for a thread about to be created: unknown to the host and never used by this friend,
/// so a "creation" can never adopt an existing thread, nor replay that of a deleted one.
pub(crate) fn new_thread_id(
    policy: &Policy,
    payload: &Value,
    key: &str,
) -> Result<ThreadId, Denial> {
    let id = str_field(payload, key)?;
    if policy.world.thread(id).is_some() || policy.grant.created().any(|t| t.as_str() == id) {
        return Err(Denial::new(
            Scope::OrchestrationOperate,
            "That chat already exists.",
        ));
    }
    Ok(ThreadId::new(id))
}

/// Keys only T3's server or its agents set; a client that sends them is impersonating one.
pub(crate) fn forbid(payload: &Value, keys: &[&str]) -> Result<(), Denial> {
    match keys.iter().find(|k| payload.get(**k).is_some()) {
        Some(_) => Err(Denial::unavailable(Scope::OrchestrationOperate)),
        None => Ok(()),
    }
}

/// `createdBy` / `creationSource`: a friend acts as a user of a client app, never as an agent,
/// the server or an MCP client.
pub(crate) fn creation_fields(payload: &Value) -> Result<(), Denial> {
    let by_user = payload
        .get("createdBy")
        .is_none_or(|v| v.as_str() == Some("user"));
    let from_app = payload
        .get("creationSource")
        .is_none_or(|v| matches!(v.as_str(), Some("web" | "mobile")));
    if by_user && from_app {
        Ok(())
    } else {
        Err(Denial::unavailable(Scope::OrchestrationOperate))
    }
}

/// Chat attachments referenced by id must belong to a visible thread or be pending uploads.
pub(crate) fn attachments(policy: &Policy, list: Option<&Value>) -> Result<(), Denial> {
    let Some(list) = list.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let list = list
        .as_array()
        .filter(|l| l.len() <= MAX_ATTACHMENTS)
        .ok_or_else(malformed)?;
    for attachment in list {
        if let Some(id) = attachment.get("id") {
            let id = id.as_str().ok_or_else(malformed)?;
            if !policy.attachment_allowed(id) {
                return Err(Denial::not_shared());
            }
        }
    }
    Ok(())
}

/// Composer context riding on a message to a thread working in `cwd`: references to threads,
/// attachments and files must stay within what the friend sees; guest attribution, other
/// environments and record kinds not reviewed here are refused.
///
/// This keeps the friend from pointing the agent at what they cannot see by reference. It does
/// not stop a friend who may reply from asking the host's agent, in words, to read or do
/// anything the agent can: the approval cap (`ChatAccess::requires_approval`) is the control for
/// that.
pub(crate) fn message_context(
    policy: &Policy,
    cwd: &str,
    context: Option<&Value>,
) -> Result<(), Denial> {
    let Some(context) = context.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    if context.get("guest").is_some() {
        return Err(Denial::unavailable(Scope::OrchestrationOperate));
    }
    let records = context["records"]
        .as_array()
        .filter(|r| r.len() <= MAX_CONTEXT_RECORDS)
        .ok_or_else(malformed)?;
    for record in records {
        match record["kind"].as_str() {
            Some("thread") => {
                visible_thread(policy, record, "threadId")?;
            }
            Some("response") => {
                visible_thread(policy, &record["citation"], "threadId")?;
                for subagent in record["subagents"].as_array().into_iter().flatten() {
                    // Subagents on another environment are the host's linked machines.
                    forbid(subagent, &["environmentId"])?;
                    visible_thread(policy, subagent, "threadId")?;
                }
            }
            Some("image" | "file") => {
                let id = str_field(record, "attachmentId")?;
                if !policy.attachment_allowed(id) {
                    return Err(Denial::not_shared());
                }
            }
            Some("mention") => {
                let path = str_field(record, "path")?;
                if policy.sandbox().resolve_in(cwd, path).is_none() {
                    return Err(Denial::path(Scope::FilesystemRead));
                }
            }
            // The friend's own words and snapshots: what they say, not what they may read.
            Some("terminal" | "element" | "preview-annotation" | "review-comment" | "skill") => {}
            _ => return Err(Denial::unavailable(Scope::OrchestrationOperate)),
        }
    }
    Ok(())
}

/// Where a new run in `project` gets its workspace: the project's root, or an existing
/// worktree of its own (see `project_worktree`), with the chats level alone. A new worktree
/// fetches its base from the remote, clones submodules and runs the host's setup script and
/// checkout hooks: it needs Git that reaches remotes.
pub(crate) fn workspace_strategy(
    policy: &Policy,
    project: &ProjectId,
    strategy: Option<&Value>,
) -> Result<(), Denial> {
    let Some(strategy) = strategy else {
        return Ok(());
    };
    let fields: &[&str] = match strategy["type"].as_str() {
        Some("root") => &["type", "branch"],
        Some("existing_worktree") => {
            project_worktree(policy, project, str_field(strategy, "worktreePath")?)?;
            &["type", "worktreePath", "branch"]
        }
        Some("worktree") => {
            policy.require(project.as_str(), Cap::GitPush)?;
            ref_name(strategy, "baseRef")?;
            if strategy
                .get("startFromOrigin")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err(malformed());
            }
            &["type", "baseRef", "branch", "startFromOrigin"]
        }
        _ => return Err(malformed()),
    };
    if !object(strategy)?
        .keys()
        .all(|k| fields.contains(&k.as_str()))
    {
        return Err(malformed());
    }
    opt_ref_name(strategy, "branch").map(|_| ())
}

/// A worktree a friend names for a thread of `project`: inside that project's root or one of
/// its visible threads' worktrees (where T3 Code's client takes them from), so the thread can
/// never lend this project's preset to another project's files.
pub(crate) fn project_worktree(
    policy: &Policy,
    project: &ProjectId,
    path: &str,
) -> Result<(), Denial> {
    if policy.sandbox().owns(path, project.as_str()) {
        Ok(())
    } else {
        Err(Denial::path(Scope::FilesystemRead))
    }
}

pub(crate) const APPROVAL_REQUIRED: &str = "approval-required";

/// Under the approval cap of `thread`, or of a new chat of `project` with `None`, friend-started
/// runs are forced into `approval-required`.
pub(crate) fn cap_runtime_mode(
    policy: &Policy,
    project: &ProjectId,
    thread: Option<&str>,
    payload: &mut Value,
) -> Result<(), Denial> {
    if policy.run_requires_approval(project.as_str(), thread) {
        *payload.get_mut("runtimeMode").ok_or_else(malformed)? =
            Value::String(APPROVAL_REQUIRED.into());
    }
    Ok(())
}

/// Under the thread's approval cap, a run may only start on it while it is already in
/// `approval-required`.
pub(crate) fn run_may_start(policy: &Policy, thread: &str) -> Result<(), Denial> {
    if policy.thread_requires_approval(thread) {
        held_run(policy, thread)
    } else {
        Ok(())
    }
}

/// That a run on the thread starts in `approval-required`, the mode it is in.
pub(crate) fn held_run(policy: &Policy, thread: &str) -> Result<(), Denial> {
    match policy
        .world
        .thread(thread)
        .and_then(|t| t.runtime_mode.as_deref())
    {
        Some(APPROVAL_REQUIRED) => Ok(()),
        _ => Err(Denial::approval_required()),
    }
}

/// Under the approval cap of `thread` (or of a new chat of `project`, with `None`), the provider
/// options of a model selection the friend sets for a run there, cut to the ones that chat
/// already holds.
///
/// An option can set the agent's own session mode, which can skip the approvals the cap holds
/// friend-started runs to. T3 counts as such a pick its synthetic `_t3/session-mode` and any
/// option the provider describes with `role: "mode"` (`isAgentModePick`, T3's
/// `apps/server/src/mcp/delegatedTaskModes.ts`), and ACP agents name and describe those options
/// themselves (`packages/provider-acp/src/server/sessionConfig.ts`): no option id is safe on
/// its face, and the policy does not see the providers' descriptions. So the cap keeps only
/// what the chat runs with already on that provider instance, as T3 lets a caller repeat what
/// it holds, and leaves out every other pick: the run gets the provider's defaults for them.
/// A new chat holds none.
pub(crate) fn cap_model_options(
    policy: &Policy,
    project: &ProjectId,
    thread: Option<&str>,
    selection: Option<&mut Value>,
) -> Result<(), Denial> {
    let Some(selection) = selection.filter(|s| !s.is_null()) else {
        return Ok(());
    };
    if !policy.run_requires_approval(project.as_str(), thread) {
        return Ok(());
    }
    let held_selection = thread
        .and_then(|thread| policy.world.thread(thread))
        .map(|t| &t.model_selection)
        .filter(|held| held["instanceId"] == selection["instanceId"]);
    let held = match held_selection {
        Some(held) => option_picks(&held["options"]).unwrap_or_default(),
        None => Vec::new(),
    };
    let holds = |id: &str, value: &Value| held.iter().any(|(i, v)| i == id && *v == value);
    match selection.get_mut("options") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(picks)) => {
            if !picks
                .iter()
                .all(|pick| pick["id"].is_string() && pick.get("value").is_some())
            {
                return Err(malformed());
            }
            picks.retain(|pick| holds(pick["id"].as_str().unwrap_or_default(), &pick["value"]));
            Ok(())
        }
        // T3 still reads the older `{id: value}` form.
        Some(Value::Object(picks)) => {
            picks.retain(|id, value| holds(id, value));
            Ok(())
        }
        Some(_) => Err(malformed()),
    }
}

/// A selection's options as `(id, value)` pairs, in either form T3 reads; `None` if malformed.
fn option_picks(options: &Value) -> Option<Vec<(String, &Value)>> {
    match options {
        Value::Null => Some(Vec::new()),
        Value::Array(picks) => picks
            .iter()
            .map(|pick| Some((pick["id"].as_str()?.to_owned(), pick.get("value")?)))
            .collect(),
        Value::Object(picks) => Some(picks.iter().map(|(id, v)| (id.clone(), v)).collect()),
        _ => None,
    }
}
