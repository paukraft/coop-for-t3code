//! Each tool's rule. A call is rebuilt as the app request it equals and judged by the app's own
//! authorization (`rpc::authorize`, `rpc::authorize_command`), whose guard then holds its answer.
//! Where a tool can do more than that request, the extra is held to the rule the app path
//! applies to it, taken off, or refused, as each rule says.
//!
//! Chats and projects a call names are looked up first, so that one the friend cannot see is
//! refused in the words T3 uses for one that does not exist, and T3 never hears of it.

use super::Failure;
use super::answer::{Expect, Listing, Walk};
use super::table::Tool;
use crate::grant::{Cap, ProjectGrant};
use crate::ids::{ProjectId, ThreadId};
use crate::policy::{Denial, Policy};
use crate::rpc::{
    self, APPROVAL_REQUIRED, Action, CommandDecision, Guard, Mine, Rpc, attachments,
    authorize_command, cap_model_options, malformed, new_chats, opt_str_field, str_field,
    workspace_strategy,
};
use crate::scope::Scope;
use serde_json::{Map, Value, json};

/// How a call goes on.
#[derive(Debug)]
pub(crate) enum Call {
    Forward {
        expect: Expect,
        guard: Guard,
        /// Starts or steers a run with the friend's words in a project held to approval: the
        /// run is held to approval mode.
        requires_approval: bool,
    },
    /// Answered here, as the app path answers the request it equals.
    Answer(Value),
}

/// The `commandId` of commands built to be judged; they are never sent.
const JUDGED_COMMAND: &str = "mcp-tool-call";

/// T3's largest page for project and thread lists (`clampedPositiveInt(100)`).
const MAX_PAGE: usize = 100;
/// T3's page sizes when a call names none (`t3_project_list`, `DEFAULT_THREAD_LIST_LIMIT`).
const PROJECT_PAGE: usize = 20;
const THREAD_PAGE: usize = 10;

pub(crate) fn authorize(policy: &Policy, tool: Tool, args: &mut Value) -> Result<Call, Failure> {
    use Tool::*;
    match tool {
        // The host's providers and models, as `server.getConfig` shows them to the friend.
        Capabilities => forward(
            Expect::Capabilities,
            app(policy, Rpc::ServerGetConfig, json!({}))?,
        ),
        // Projects are rows of the shell (`orchestration.subscribeShell`).
        ProjectList => {
            let walk = walk(policy, args, PROJECT_PAGE, false)?;
            forward(
                Expect::Projects(walk),
                app(policy, Rpc::SubscribeShell, json!({}))?,
            )
        }
        ProjectRead => {
            let project = shared_project(
                policy,
                str_field(args, "projectId").map_err(Failure::denied)?,
            )?;
            forward(
                Expect::Project(project),
                app(policy, Rpc::SubscribeShell, json!({}))?,
            )
        }
        ThreadList => thread_list(policy, args),
        // `orchestration.searchThreads`. The app's search spans every project and keeps the
        // visible matches; a project named here must be shared, or T3 would search a hidden one.
        ThreadSearch => {
            if let Some(project) = opt_str_field(args, "projectId").map_err(Failure::denied)? {
                shared_project(policy, project)?;
            }
            let query = json!({"query": args["query"]});
            forward(Expect::Matches, app(policy, Rpc::SearchThreads, query)?)
        }
        ThreadRead => {
            let thread = thread(policy, args)?;
            let guard = app(policy, Rpc::GetThreadProjection, thread_payload(&thread))?;
            forward(Expect::Read(thread), guard)
        }
        // Watching a chat's run is `orchestration.subscribeThread`.
        ThreadWait => {
            let thread = thread(policy, args)?;
            let guard = app(policy, Rpc::SubscribeThread, thread_payload(&thread))?;
            forward(Expect::Waited(thread), guard)
        }
        // `vcs.listRefs` in the chat's folder.
        WorktreeList => {
            let thread = thread(policy, args)?;
            let cwd = policy
                .thread_cwd(thread.as_str())
                .ok_or_else(Failure::thread_not_found)?;
            forward(
                Expect::Refs,
                app(policy, Rpc::VcsListRefs, json!({"cwd": cwd}))?,
            )
        }
        ThreadSend => {
            let thread = thread(policy, args)?;
            let expect = Expect::Sent(thread.clone());
            command(policy, thread, "message.dispatch", &[], expect, true)
        }
        // `stop` is the chat's Stop button (`thread.stop`), else the run's (`run.interrupt`).
        ThreadInterrupt => {
            let thread = thread(policy, args)?;
            let kind = if args["stop"] == true {
                "thread.stop"
            } else {
                "run.interrupt"
            };
            let expect = Expect::Interrupted(thread.clone());
            command(policy, thread, kind, &[], expect, false)
        }
        // Renaming, as `thread.metadata.update` with `title` or `regenerateTitle`.
        ThreadUpdate => {
            let thread = thread(policy, args)?;
            let field = match action(args)? {
                "rename" => ("title", args["title"].clone()),
                "regenerate_title" => ("regenerateTitle", Value::Bool(true)),
                other => return Err(unknown_action(other)),
            };
            let expect = Expect::Updated(thread.clone());
            command(
                policy,
                thread,
                "thread.metadata.update",
                &[field],
                expect,
                false,
            )
        }
        WorkflowStop => {
            let thread = thread(policy, args)?;
            let payload = json!({"threadId": thread.as_str(), "subagentId": args["subagentId"]});
            forward(Expect::Nothing, app(policy, Rpc::StopWorkflow, payload)?)
        }
        Queue => queue(policy, args),
        PendingRequest => {
            let thread = thread(policy, args)?;
            match action(args)? {
                "list" => read_thread(policy, thread, Expect::RequestIds),
                "read" => read_thread(policy, thread, Expect::Questions),
                // Answers to the agent's questions only: T3 never approves its actions here.
                "respond" => {
                    let kind = "runtime-request.respond";
                    command(policy, thread, kind, &[], Expect::Sequence, false)
                }
                other => Err(unknown_action(other)),
            }
        }
        // Reading the chat's model and modes, or switching its model
        // (`thread.model-selection.set`; `provider.switch` is judged alike). The model the next
        // runs use is set here: under the cap its options are cut as the app's command's are,
        // and T3 is asked to hold it to approval mode too (it then refuses agent mode picks
        // itself, and changes to a chat that runs in a broader mode).
        ThreadConfigure => {
            let thread = thread(policy, args)?;
            if args["modelSelection"].is_null() {
                read_thread(policy, thread.clone(), Expect::Configuration(thread))
            } else {
                let project = policy
                    .thread(thread.as_str())
                    .ok_or_else(Failure::thread_not_found)?
                    .project_id;
                let selection = args.get_mut("modelSelection");
                cap_model_options(policy, project, Some(thread.as_str()), selection)
                    .map_err(Failure::denied)?;
                let kind = "thread.model-selection.set";
                command(policy, thread, kind, &[], Expect::Sequence, true)
            }
        }
        ThreadLaunch => launch(policy, args),
        ThreadOrganize => organize(policy, args),
    }
}

/// `t3_thread_list` is the shell's chats. T3 pages over every chat of the project, or of all
/// projects, so where some are hidden its cursors and total count them: the proxy then asks for
/// T3's pages of its largest size and pages the visible rows itself (`answer::Walk`). Only a
/// project shared with all its chats has nothing hidden, and pages as T3 pages it.
///
/// Which chats a `snoozed` filter keeps shows which are snoozed, the host's organisation that
/// the app shows only a friend who may organize: it needs Organize on every project listed.
fn thread_list(policy: &Policy, args: &mut Value) -> Result<Call, Failure> {
    let all_projects = args["allProjects"] == true;
    let project = opt_str_field(args, "projectId").map_err(Failure::denied)?;
    if !args["snoozed"].is_null() {
        let listed: Vec<&str> = match project {
            Some(project) if !all_projects => vec![project],
            _ => policy.shared_projects().map(|p| p.id.as_str()).collect(),
        };
        for project in listed {
            policy
                .require(project, Cap::Organize)
                .map_err(Failure::denied)?;
        }
    }
    let whole = match project {
        // T3 then lists every project, whatever `projectId` says.
        _ if all_projects => false,
        Some(project) => {
            shared_project(policy, project)?;
            policy
                .grant
                .project(project)
                .is_some_and(ProjectGrant::shows_every_chat)
        }
        None => {
            return Err(Failure::new(
                "target_required",
                "Pass projectId, or allProjects: true for every project.",
            ));
        }
    };
    let listing = if whole {
        Listing::Whole
    } else {
        Listing::Walked(walk(policy, args, THREAD_PAGE, true)?)
    };
    forward(
        Expect::Threads(listing),
        app(policy, Rpc::SubscribeShell, json!({}))?,
    )
}

/// `t3_queue`: reading the chat's queued messages is reading the chat; changing them is the
/// app's `queued-run.*` commands. Rewriting one (`edit`) or sending it now
/// (`promote_to_steer`) puts the friend's words into a run, so the approval cap holds them as
/// it holds a send; reordering or cancelling adds nothing to a run.
fn queue(policy: &Policy, args: &Value) -> Result<Call, Failure> {
    let thread = thread(policy, args)?;
    match action(args)? {
        "list" => read_thread(policy, thread, Expect::QueueList),
        "read" => read_thread(policy, thread, Expect::QueueEntry),
        action => {
            let (kind, starts_runs) = match action {
                // What a queued message says is what will run.
                "edit" => ("queued-run.edit", true),
                "cancel" => ("queued-run.cancel", false),
                "reorder" => ("queued-run.reorder", false),
                "promote_to_steer" => ("queued-message.promote-to-steer", true),
                other => return Err(unknown_action(other)),
            };
            command(policy, thread, kind, &[], Expect::Sequence, starts_runs)
        }
    }
}

/// `t3_thread_organize`: the app's organisation commands. `mark_unread` would move the host's
/// unread marker, so it is answered here, as the app's `thread.mark-unread` is.
fn organize(policy: &Policy, args: &Value) -> Result<Call, Failure> {
    let thread = thread(policy, args)?;
    let by_user = ("reason", json!("user"));
    let (kind, fields) = match action(args)? {
        "pin" => ("thread.pin", vec![]),
        "unpin" => ("thread.unpin", vec![]),
        "snooze" => (
            "thread.snooze",
            vec![("snoozedUntil", args["snoozedUntil"].clone())],
        ),
        "unsnooze" => ("thread.unsnooze", vec![by_user]),
        "settle" => ("thread.settle", vec![]),
        "unsettle" => ("thread.unsettle", vec![by_user]),
        "archive" => ("thread.archive", vec![]),
        "unarchive" => ("thread.unarchive", vec![]),
        "mark_unread" => ("thread.mark-unread", vec![]),
        other => return Err(unknown_action(other)),
    };
    command(policy, thread, kind, &fields, Expect::Organized, false)
}

/// `t3_thread_launch` is `orchestration.launchThread` for a new chat, judged by that request's
/// checks: new chats in the project, its workspace, its attachments, the approval cap. What the
/// tool does beyond that request:
/// - `scratch` makes the host's "No project" project (`projects.ensureScratch`): refused.
/// - Without `workspaceStrategy`, T3 starts the chat in a new worktree where the project's
///   settings or `t3.json` say so, which needs Git that reaches remotes. Where that is not in
///   force the chat starts in the project's folder, as the friend's app would have to ask.
/// - `delegatedFrom` and `workflowRun` are server bookkeeping a linked environment writes (the
///   app's `thread.create` loses them): taken off, so delegating still works.
/// - T3 picks the chat's id: the answer names it, and it becomes the friend's (see `answer`).
fn launch(policy: &Policy, args: &mut Value) -> Result<Call, Failure> {
    if args["scratch"] == true {
        return Err(Failure::denied(Denial::unavailable(
            Scope::OrchestrationOperate,
        )));
    }
    let project = shared_project(
        policy,
        str_field(args, "projectId").map_err(Failure::denied)?,
    )?;
    new_chats(policy, &project).map_err(Failure::denied)?;
    let launch = object(args)?;
    match launch.get("workspaceStrategy") {
        None | Some(Value::Null) => {
            if policy.require(project.as_str(), Cap::GitPush).is_err() {
                launch.insert("workspaceStrategy".into(), json!({"type": "root"}));
            }
        }
        strategy => workspace_strategy(policy, &project, strategy).map_err(Failure::denied)?,
    }
    attachments(policy, launch.get("attachments")).map_err(Failure::denied)?;
    let selection = launch.get_mut("modelSelection");
    cap_model_options(policy, &project, None, selection).map_err(Failure::denied)?;
    launch.remove("delegatedFrom");
    launch.remove("workflowRun");
    // As `cap_runtime_mode` does for `launchThread`; the tool may leave the mode out.
    let requires_approval = policy.grant.new_chat_requires_approval(project.as_str());
    if requires_approval {
        launch.insert("runtimeMode".into(), json!(APPROVAL_REQUIRED));
    }
    Ok(Call::Forward {
        expect: Expect::Launched(project, policy.world.sequence()),
        guard: Guard::Always,
        requires_approval,
    })
}

/// The app request `rpc`, judged as the app's are; the guard its answer is held to.
fn app(policy: &Policy, rpc: Rpc, mut payload: Value) -> Result<Guard, Failure> {
    match rpc::authorize(policy, rpc, &mut payload, &Mine::default()).map_err(Failure::denied)? {
        Action::Forward { guard, .. } => Ok(guard),
        // None of the requests above is answered by the proxy itself.
        Action::Answer(_) | Action::Stream(_) => Err(Failure::unexpected()),
    }
}

/// The app command `kind` on `thread`, judged as the app's are. It carries the `fields` the
/// app's rule for it looks at; the tool's arguments go to T3 as they are.
fn command(
    policy: &Policy,
    thread: ThreadId,
    kind: &str,
    fields: &[(&str, Value)],
    expect: Expect,
    starts_runs: bool,
) -> Result<Call, Failure> {
    let mut command =
        json!({"type": kind, "commandId": JUDGED_COMMAND, "threadId": thread.as_str()});
    for (key, value) in fields {
        command[*key] = value.clone();
    }
    match authorize_command(policy, &mut command, &Mine::default()).map_err(Failure::denied)? {
        CommandDecision::Absorb => Ok(Call::Answer(json!({"sequence": policy.world.sequence()}))),
        CommandDecision::Forward { .. } | CommandDecision::Delete { .. } => Ok(Call::Forward {
            expect,
            requires_approval: starts_runs && policy.thread_requires_approval(thread.as_str()),
            guard: Guard::Thread(thread),
        }),
    }
}

/// Forwarded under `guard`, starting no run.
fn forward(expect: Expect, guard: Guard) -> Result<Call, Failure> {
    Ok(Call::Forward {
        expect,
        guard,
        requires_approval: false,
    })
}

/// A read of the chat, as `orchestration.getThreadProjection`.
fn read_thread(policy: &Policy, thread: ThreadId, expect: Expect) -> Result<Call, Failure> {
    forward(
        expect,
        app(policy, Rpc::GetThreadProjection, thread_payload(&thread))?,
    )
}

fn thread_payload(thread: &ThreadId) -> Value {
    json!({"threadId": thread.as_str()})
}

/// The chat a call names, which the friend must see. T3 defaults it to the calling agent's own
/// chat, which a call from another environment has not.
fn thread(policy: &Policy, args: &Value) -> Result<ThreadId, Failure> {
    if args.get("threadId").is_none_or(Value::is_null) {
        return Err(Failure::new(
            "target_required",
            "Pass threadId: this call does not come from a T3 thread here.",
        ));
    }
    let id = str_field(args, "threadId").map_err(Failure::denied)?;
    match policy.thread(id) {
        Some(_) => Ok(ThreadId::new(id)),
        None => Err(Failure::thread_not_found()),
    }
}

fn shared_project(policy: &Policy, id: &str) -> Result<ProjectId, Failure> {
    match policy.project(id) {
        Some(_) => Ok(ProjectId::new(id)),
        None => Err(Failure::project_not_found(id)),
    }
}

fn action(args: &Value) -> Result<&str, Failure> {
    args["action"]
        .as_str()
        .ok_or_else(|| Failure::invalid("Pass an action."))
}

fn unknown_action(action: &str) -> Failure {
    Failure::invalid(format!("Unknown action `{action}`."))
}

fn object(args: &mut Value) -> Result<&mut Map<String, Value>, Failure> {
    args.as_object_mut()
        .ok_or_else(|| Failure::denied(malformed()))
}

/// A list's paging as the friend asked for it (`cursor`, and `limit` clamped as T3 clamps it),
/// with the call rewritten to ask T3 for its first, largest page. The walk keeps the call to
/// ask for the next ones: lists take no `clientRequestId`, so it holds nothing to namespace.
fn walk(
    policy: &Policy,
    args: &mut Value,
    default_limit: usize,
    counts_all: bool,
) -> Result<Box<Walk>, Failure> {
    let count = |key: &str| -> Result<Option<usize>, Failure> {
        match &args[key] {
            Value::Null => Ok(None),
            value => value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| Failure::denied(malformed())),
        }
    };
    let cursor = count("cursor")?.unwrap_or(0);
    let limit = match count("limit")? {
        Some(0) => return Err(Failure::denied(malformed())),
        Some(limit) => limit.min(MAX_PAGE),
        None => default_limit,
    };
    let list = object(args)?;
    list.remove("cursor");
    list.insert("limit".into(), json!(MAX_PAGE));
    Ok(Box::new(Walk::new(
        cursor,
        limit,
        counts_all,
        args.clone(),
        policy.grant,
    )))
}
