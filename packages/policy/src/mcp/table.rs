//! The default-deny tool table: every tool T3 forwards to a linked environment (those whose
//! parameters hold `environmentId: OrchestratorMcpEnvironmentTarget`, T3's `McpToolAccess`), with
//! what a friend's agent may do with it. Tools not listed are refused like refused ones: T3's
//! thread-only tools never reach a linked environment, and tools T3 adds later stay closed until
//! reviewed here.

use super::Failure;
use serde_json::Value;

/// A tool a friend's agent may call, each judged by the app request it equals (see `call`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Capabilities,
    ProjectList,
    ProjectRead,
    ThreadList,
    ThreadSearch,
    ThreadRead,
    ThreadWait,
    WorktreeList,
    ThreadSend,
    ThreadInterrupt,
    ThreadUpdate,
    WorkflowStop,
    Queue,
    PendingRequest,
    ThreadConfigure,
    ThreadLaunch,
    ThreadOrganize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listed {
    Allowed(Tool),
    Refused,
}

use Listed::*;
use Tool::*;

pub(crate) const TOOL_TABLE: &[(&str, Listed)] = &[
    // Reads: a visible chat or a shared project, answers cut to what the app shows.
    ("orchestrator_capabilities", Allowed(Capabilities)),
    ("t3_project_list", Allowed(ProjectList)),
    ("t3_project_read", Allowed(ProjectRead)),
    ("t3_thread_list", Allowed(ThreadList)),
    ("t3_thread_search", Allowed(ThreadSearch)),
    ("t3_thread_read", Allowed(ThreadRead)),
    ("t3_thread_wait", Allowed(ThreadWait)),
    ("t3_worktree_list", Allowed(WorktreeList)),
    // Replies, and what the app lets a friend who may reply do in a chat.
    ("t3_thread_send", Allowed(ThreadSend)),
    ("t3_thread_interrupt", Allowed(ThreadInterrupt)),
    ("t3_thread_update", Allowed(ThreadUpdate)),
    ("t3_workflow_stop", Allowed(WorkflowStop)),
    ("t3_queue", Allowed(Queue)),
    ("t3_pending_request", Allowed(PendingRequest)),
    ("t3_thread_configure", Allowed(ThreadConfigure)),
    // New chats.
    ("t3_thread_launch", Allowed(ThreadLaunch)),
    // The host's organisation of its sidebar.
    ("t3_thread_organize", Allowed(ThreadOrganize)),
    // Forks make a chat whose id T3 picks and merges move context between chats; not mapped
    // onto the app's `thread.fork` / `thread.merge_back` yet.
    ("t3_thread_transfer", Refused),
    // The host's machine, settings and projects: refused in the app as well.
    ("t3_environment_read", Refused),
    ("t3_environment_preferences_update", Refused),
    ("t3_project_create", Refused),
    ("t3_project_update", Refused),
    ("t3_project_delete", Refused),
    ("t3_project_clone", Refused),
    // Automations run unattended with the host's authority; none are the friend's.
    ("schedule_task", Refused),
    ("list_scheduled_tasks", Refused),
    ("delete_scheduled_task", Refused),
    ("run_scheduled_task_now", Refused),
    // The host's forge account.
    ("link_pull_request", Refused),
    ("link_pull_requests", Refused),
    ("unlink_pull_request", Refused),
    ("unlink_pull_requests", Refused),
    ("list_thread_pull_requests", Refused),
    ("watch_pull_request", Refused),
    ("unwatch_pull_request", Refused),
    ("write_pull_request_guides", Refused),
    ("read_pull_request_guide", Refused),
    ("pull_request_read", Refused),
    ("pull_request_list", Refused),
    ("pull_request_create", Refused),
    ("pull_request_update", Refused),
    ("pull_request_respond", Refused),
    ("pull_request_review", Refused),
    ("pull_request_merge", Refused),
    ("ci_logs", Refused),
    ("ci_rerun", Refused),
];

pub(crate) fn lookup(name: &str) -> Option<Tool> {
    match TOOL_TABLE.iter().find(|(n, _)| *n == name)?.1 {
        Allowed(tool) => Some(tool),
        Refused => None,
    }
}

impl Tool {
    /// The arguments T3 declares for the tool, less `environmentId`: the friend's T3 Code takes
    /// it off, and one that arrives would have the host's T3 Code forward the call to one of the
    /// host's own linked machines. Any other argument is refused, not passed on: one T3 learns
    /// later can carry authority the rules here never weighed.
    pub(crate) fn arguments(self) -> &'static [&'static str] {
        match self {
            Capabilities => &["search"],
            ProjectList => &["cursor", "limit"],
            ProjectRead => &["projectId"],
            ThreadList => &[
                "projectId",
                "allProjects",
                "statuses",
                "titleContains",
                "settled",
                "snoozed",
                "includeSubagents",
                "cursor",
                "limit",
            ],
            ThreadSearch => &["query", "limit", "projectId"],
            // `beforePosition` too: the friend's T3 Code asks for the newest page with it.
            ThreadRead => &[
                "threadId",
                "itemId",
                "textOffset",
                "view",
                "afterPosition",
                "beforePosition",
                "limit",
                "runLimit",
                "maxCharsPerItem",
            ],
            ThreadWait => &[
                "threadId",
                "runId",
                "timeoutMs",
                "untilDelegatedWorkSettled",
                "untilOutput",
            ],
            WorktreeList => &[
                "threadId",
                "query",
                "cursor",
                "limit",
                "refKind",
                "includeMatchingRemoteRefs",
            ],
            ThreadSend => &[
                "threadId",
                "message",
                "mode",
                "freshContext",
                "outputSchema",
                "clientRequestId",
            ],
            ThreadInterrupt => &["threadId", "runId", "reason", "stop", "clientRequestId"],
            ThreadUpdate => &["threadId", "action", "title", "clientRequestId"],
            WorkflowStop => &["threadId", "subagentId"],
            Queue => &[
                "action",
                "threadId",
                "queuedRunId",
                "text",
                "beforeRunId",
                "targetRunId",
                "cursor",
                "limit",
            ],
            PendingRequest => &["action", "threadId", "requestId", "answers"],
            ThreadConfigure => &["threadId", "modelSelection"],
            ThreadLaunch => &[
                "projectId",
                "scratch",
                "title",
                "generateTitle",
                "modelSelection",
                "runtimeMode",
                "interactionMode",
                "workspaceStrategy",
                "message",
                "attachments",
                "outputSchema",
                "clientRequestId",
                "delegatedFrom",
                "workflowRun",
            ],
            ThreadOrganize => &["threadId", "action", "snoozedUntil"],
        }
    }
}

const MAX_NAMED_ARGUMENTS: usize = 5;
const MAX_ARGUMENT_NAME_CHARS: usize = 64;

/// The call's arguments are an object with no argument the tool does not take. Refused in T3's
/// own words (`advertisedArgumentsOnly`), which the friend's T3 Code reads: on `t3_thread_read`
/// it retries without a cursor an older host refuses.
pub(crate) fn accepted(name: &str, tool: Tool, arguments: &Value) -> Result<(), Failure> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Failure::invalid(format!(
            "Invalid parameters for tool '{name}': arguments must be an object."
        )));
    };
    let known = tool.arguments();
    let unknown: Vec<&String> = arguments
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let named: Vec<String> = unknown
        .iter()
        .take(MAX_NAMED_ARGUMENTS)
        .map(|key| {
            let cut: String = key.chars().take(MAX_ARGUMENT_NAME_CHARS).collect();
            Value::String(cut).to_string()
        })
        .collect();
    let more = match unknown.len().checked_sub(named.len()) {
        Some(0) | None => String::new(),
        Some(more) => format!(" and {more} more"),
    };
    let plural = if unknown.len() == 1 { "" } else { "s" };
    Err(Failure::invalid(format!(
        "Invalid parameters for tool '{name}': Unknown argument{plural} {}{more}. Accepted arguments: {}.",
        named.join(", "),
        known.join(", "),
    )))
}
