//! What a friend's agent sees of T3's answers: what the app shows the friend, in the shape the
//! tool's success schema (T3's `packages/contracts`) gives it, so that the friend's T3 Code,
//! which decodes it strictly, still reads it. Rows of chats and projects the friend cannot see
//! are left out, fields the app does not carry are taken out (or, where the schema requires
//! them, emptied), chat links point at the environment the friend knows the host as, and an
//! answer of any other shape is refused rather than passed on.

use super::table::Tool;
use super::{FAILURES, Failure};
use crate::grant::{Cap, Grant};
use crate::identity::Identity;
use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::policy::{Denial, Policy};
use crate::rpc::{Event, match_visible};
use serde_json::{Map, Value, json};

/// The answer a forwarded call is expected to have, by its tool (and action).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Expect {
    /// `OrchestratorMcpCapabilitiesResult`.
    Capabilities,
    /// `{projects: Project[], nextCursor}`.
    Projects(Box<Walk>),
    /// `Project`.
    Project(ProjectId),
    /// `OrchestratorMcpThreadListResult`.
    Threads(Listing),
    /// `t3_thread_search`'s `{currentThreadId?, matches}`.
    Matches,
    /// `OrchestratorMcpThreadReadResult`.
    Read(ThreadId),
    /// `OrchestratorMcpThreadWaitResult`.
    Waited(ThreadId),
    /// `VcsListRefsResult`.
    Refs,
    /// `OrchestratorMcpThreadSendResult`.
    Sent(ThreadId),
    /// `OrchestratorMcpThreadInterruptResult`.
    Interrupted(ThreadId),
    /// `ThreadMetadataMcpUpdateResult`.
    Updated(ThreadId),
    /// `{}`.
    Nothing,
    /// `OrchestrationV2DispatchCommandResult`.
    Sequence,
    /// `t3_thread_organize`: a dispatch result, or `{settlesWhenTurnEnds: true}`.
    Organized,
    /// `t3_queue` list: `{items, nextCursor}`.
    QueueList,
    /// `t3_queue` read: one entry.
    QueueEntry,
    /// `t3_pending_request` list: `{requestIds}`.
    RequestIds,
    /// `t3_pending_request` read: `{requestId, questions}`.
    Questions,
    /// `t3_thread_configure` read: `{threadId, modelSelection, runtimeMode, interactionMode}`.
    Configuration(ThreadId),
    /// `t3_thread_launch`'s result, a new chat of this project: one the mirror did not know at
    /// this sequence.
    Launched(ProjectId, u64),
}

/// How a list's pages reach the friend.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Listing {
    /// As T3 pages it: nothing in it is hidden.
    Whole,
    /// Paged here over the visible rows of T3's pages.
    Walked(Box<Walk>),
}

/// What a result comes to: the answer, or T3's next page first.
pub(crate) enum Outcome {
    Done(Value, Vec<Event>),
    /// Call again with these arguments and judge the result by this.
    Next(Value, Expect),
}

/// T3's pages a list may be walked over for one call. Each is one call of T3's largest page
/// (100 rows), so this covers 10,000 rows matching the call's filters, thousands of chats even
/// with their subagents, while one call never costs the host more than that. Beyond it the
/// call is refused: a list cut short would say the rest does not exist.
const MAX_PAGES: usize = 100;

/// A list paged here: T3 pages over every row, hidden ones too, so its cursors and counts
/// would count them. The proxy walks T3's pages from the first, of T3's largest size, and
/// pages the visible rows itself, in the friend's own cursor and limit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Walk {
    /// The page the friend asked for, in visible rows.
    cursor: usize,
    limit: usize,
    /// The list answers with `total`, the visible rows of the whole list, which only its last
    /// page tells: such a walk goes to the end. One without (`t3_project_list`) ends once a
    /// visible row past the friend's page shows that there is a next one.
    counts_all: bool,
    /// The call as forwarded, sent again with T3's cursor for each next page.
    arguments: Value,
    /// The grant the pages so far were filtered by.
    grant: Grant,
    pages: usize,
    /// T3's cursor the last page was asked for at.
    upstream: u64,
    /// Visible rows seen so far, and those of them on the friend's page.
    seen: usize,
    rows: Vec<Value>,
}

/// Where a walk stands after a page.
enum Walked {
    /// The friend's page, its next cursor and the visible total so far (all of it when the
    /// walk reached T3's end).
    Done(Vec<Value>, Value, usize),
    Next(Value, Box<Walk>),
}

const CAPABILITIES: [&str; 7] = [
    "parentThreadId",
    "inheritedProviderInstanceId",
    "inheritedModel",
    "runtimeMode",
    "interactionMode",
    "providers",
    "features",
];
const PROVIDER: [&str; 7] = [
    "providerInstanceId",
    "driverKind",
    "displayName",
    "models",
    "canRunChildTask",
    "canRunCrossProviderChildTask",
    "constraints",
];

/// `Project`'s required fields, and the optional ones the app's shell carries (`PROJECT_KEYS`).
/// Left out: the repository identity, the host's pinning and pulling, and tracked folders.
const PROJECT: [&str; 8] = [
    "id",
    "title",
    "workspaceRoot",
    "defaultModelSelection",
    "scripts",
    "createdAt",
    "updatedAt",
    "deletedAt",
];
const PROJECT_OPTIONAL: [&str; 4] = [
    "faviconPath",
    "projectIcon",
    "defaultThreadEnvMode",
    "archivedAt",
];

/// `OrchestratorMcpThreadListItem`'s required fields. Left out of the optional ones: pull
/// requests (the host's forge) and `delegatedFrom` (another machine's chat), as the shell does.
const LIST_ITEM: [&str; 21] = [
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
];
/// Optional fields of a chat's row the friend gets, list item or read (`lastTitleRegeneration`
/// is only a read's).
const THREAD_OPTIONAL: [&str; 5] = [
    "link",
    "lastTitleRegeneration",
    "pinned",
    "blockedOnThreadWait",
    "pendingBackgroundTasks",
];
/// `OrchestratorMcpThreadDetail`'s required fields.
const DETAIL: [&str; 28] = [
    "threadId",
    "projectId",
    "title",
    "createdBy",
    "creationSource",
    "status",
    "latestRunId",
    "activeRunId",
    "providerInstanceId",
    "model",
    "runtimeMode",
    "interactionMode",
    "linkedPullRequest",
    "titleRegeneration",
    "branch",
    "worktreePath",
    "parentThreadId",
    "relationshipToParent",
    "runCount",
    "itemCount",
    "pendingRequestCount",
    "archived",
    "settled",
    "settledAt",
    "snoozed",
    "snoozedUntil",
    "createdAt",
    "updatedAt",
];
/// `OrchestratorMcpCapabilitiesResult.features`, all required.
const FEATURES: [&str; 8] = [
    "appOwnedSubagents",
    "asyncPolling",
    "cancellation",
    "batchThreadCreation",
    "threadManagement",
    "incrementalThreadRead",
    "scheduledTasks",
    "maxBatchThreads",
];
/// `OrchestratorMcpThreadRun`'s required fields.
const RUN: [&str; 8] = [
    "runId",
    "ordinal",
    "status",
    "providerInstanceId",
    "model",
    "requestedAt",
    "startedAt",
    "completedAt",
];
/// `OrchestratorMcpThreadTimelineItem`'s required fields.
const ITEM: [&str; 14] = [
    "position",
    "visibility",
    "sourceThreadId",
    "itemId",
    "runId",
    "messageId",
    "createdBy",
    "creationSource",
    "type",
    "status",
    "title",
    "text",
    "textTruncated",
    "updatedAt",
];
const QUEUE_ENTRY: [&str; 3] = ["queuedRunId", "text", "truncated"];

pub(crate) fn success(
    policy: &Policy,
    identity: &Identity,
    expect: &Expect,
    mut value: Value,
) -> Result<Outcome, Failure> {
    let result = object(&mut value)?;
    let mut events = Vec::new();
    match expect {
        Expect::Capabilities => {
            fields(result, &CAPABILITIES, &["inheritedOptions"])?;
            fields(object(&mut result["features"])?, &FEATURES, &[])?;
            for provider in rows(result, "providers")?.iter_mut().map(object) {
                let provider = provider?;
                fields(provider, &PROVIDER, &["omittedModels", "runtimeModes"])?;
                // T3 writes the provider's own status message there, which the app's provider
                // rows leave out (`config::PROVIDER_KEYS`); whether it is ready, the friend's
                // T3 Code learns from its own config view.
                provider.insert("constraints".into(), json!([]));
                for model in rows(provider, "models")?.iter_mut().map(object) {
                    // `favorite` marks the host's favorites, which the app's settings carry.
                    fields(model?, &["id"], &["label", "options", "favorite"])?;
                }
            }
        }
        Expect::Projects(walk) => {
            fields(result, &["projects", "nextCursor"], &[])?;
            let mut projects = Vec::new();
            for mut project in std::mem::take(rows(result, "projects")?) {
                if shared_project(policy, object(&mut project)?)? {
                    projects.push(project);
                }
            }
            match walk
                .clone()
                .step(policy, projects, result.get("nextCursor"))?
            {
                Walked::Next(arguments, walk) => {
                    return Ok(Outcome::Next(arguments, Expect::Projects(walk)));
                }
                Walked::Done(page, next, _) => {
                    result.insert("projects".into(), Value::Array(page));
                    result.insert("nextCursor".into(), next);
                }
            }
        }
        Expect::Project(id) => {
            let named = result.get("id").and_then(Value::as_str) == Some(id.as_str());
            if !named || !shared_project(policy, result)? {
                return Err(Failure::project_not_found(id.as_str()));
            }
        }
        Expect::Threads(listing) => {
            let required = [
                "projectId",
                "currentThreadId",
                "threads",
                "nextCursor",
                "total",
            ];
            fields(result, &required, &[])?;
            // The calling agent's own chat, which a call from elsewhere has not.
            result.insert("currentThreadId".into(), Value::Null);
            let threads = rows(result, "threads")?;
            threads.retain(|row| match_visible(policy, row));
            for row in threads.iter_mut() {
                thread_row(policy, identity, object(row)?, &LIST_ITEM)?;
            }
            if let Listing::Walked(walk) = listing {
                let threads = std::mem::take(threads);
                match walk
                    .clone()
                    .step(policy, threads, result.get("nextCursor"))?
                {
                    Walked::Next(arguments, walk) => {
                        let expect = Expect::Threads(Listing::Walked(walk));
                        return Ok(Outcome::Next(arguments, expect));
                    }
                    Walked::Done(page, next, total) => {
                        result.insert("threads".into(), Value::Array(page));
                        result.insert("nextCursor".into(), next);
                        result.insert("total".into(), json!(total));
                    }
                }
            }
        }
        Expect::Matches => {
            fields(result, &["matches"], &[])?;
            let matches = rows(result, "matches")?;
            matches.retain(|found| match_visible(policy, found));
            for found in matches.iter_mut().map(object) {
                let found = found?;
                let required = ["threadId", "projectId", "title", "source"];
                fields(found, &required, &["link", "snippet", "messageCreatedAt"])?;
                link(identity, found);
            }
        }
        // The chat's items pass as the app's projections carry them (`subscribeThread`,
        // `getThreadProjection`), those it inherits from a fork's ancestors included, with the
        // ids of the chats they come from and of the chats that sent them.
        Expect::Read(thread) => {
            let required = ["thread", "recentRuns", "items", "nextPosition", "hasMore"];
            fields(result, &required, &["earlierPosition"])?;
            let detail = result
                .get_mut("thread")
                .ok_or_else(Failure::unexpected)
                .and_then(object)?;
            same_thread(detail, thread)?;
            thread_row(policy, identity, detail, &DETAIL)?;
            let worktree = confined(policy, detail.get("worktreePath"));
            detail.insert("worktreePath".into(), worktree);
            for run in rows(result, "recentRuns")?.iter_mut().map(object) {
                fields(run?, &RUN, &["executedModel"])?;
            }
            for item in rows(result, "items")?.iter_mut().map(object) {
                let item = item?;
                fields(
                    item,
                    &ITEM,
                    &["subagentId", "senderThreadId", "nextTextOffset"],
                )?;
                id(item.get("sourceThreadId"))?.ok_or_else(Failure::unexpected)?;
                id(item.get("senderThreadId"))?;
            }
        }
        Expect::Waited(thread) => {
            let required = ["threadId", "runId", "status", "timedOut"];
            fields(result, &required, &["next", "resultRun", "output"])?;
            same_thread(result, thread)?;
            if let Some(run) = result.get_mut("resultRun") {
                fields(object(run)?, &["runId", "status"], &[])?;
            }
        }
        Expect::Refs => {
            let required = [
                "refs",
                "isRepo",
                "hasPrimaryRemote",
                "nextCursor",
                "totalCount",
            ];
            fields(result, &required, &["isAtRepositoryRoot"])?;
            for git_ref in rows(result, "refs")?.iter_mut().map(object) {
                let git_ref = git_ref?;
                let required = ["name", "current", "isDefault", "worktreePath"];
                fields(
                    git_ref,
                    &required,
                    &["isRemote", "remoteName", "upstreamRef"],
                )?;
                // Other chats' checkouts of the repository, which may be hidden ones.
                let worktree = confined(policy, git_ref.get("worktreePath"));
                git_ref.insert("worktreePath".into(), worktree);
            }
        }
        Expect::Sent(thread) => {
            let required = ["threadId", "messageId", "runId", "status", "delivery"];
            fields(result, &required, &["link", "taskId"])?;
            same_thread(result, thread)?;
            link(identity, result);
        }
        Expect::Interrupted(thread) => {
            fields(result, &["threadId", "runId", "status"], &[])?;
            same_thread(result, thread)?;
        }
        Expect::Updated(thread) => {
            let required = [
                "threadId",
                "action",
                "commandId",
                "sequence",
                "title",
                "titleRegeneration",
                "linkedPullRequest",
                "updatedAt",
            ];
            fields(result, &required, &[])?;
            same_thread(result, thread)?;
            result.insert("linkedPullRequest".into(), Value::Null);
        }
        Expect::Nothing => result.clear(),
        Expect::Sequence => fields(result, &["sequence"], &[])?,
        Expect::Organized if result.contains_key("settlesWhenTurnEnds") => {
            fields(result, &["settlesWhenTurnEnds"], &[])?
        }
        Expect::Organized => fields(result, &["sequence"], &[])?,
        Expect::QueueList => {
            fields(result, &["items", "nextCursor"], &[])?;
            for entry in rows(result, "items")?.iter_mut().map(object) {
                fields(entry?, &QUEUE_ENTRY, &[])?;
            }
        }
        Expect::QueueEntry => fields(result, &QUEUE_ENTRY, &[])?,
        Expect::RequestIds => fields(result, &["requestIds"], &[])?,
        Expect::Questions => fields(result, &["requestId", "questions"], &[])?,
        Expect::Configuration(thread) => {
            let required = [
                "threadId",
                "modelSelection",
                "runtimeMode",
                "interactionMode",
            ];
            fields(result, &required, &[])?;
            same_thread(result, thread)?;
        }
        Expect::Launched(project, since) => {
            let required = ["threadId", "projectId", "modelSelection", "runId", "status"];
            fields(result, &required, &["link"])?;
            if let Some(thread) = launched(policy, result, project, *since)? {
                events.push(Event::ThreadCreated {
                    project_id: project.clone(),
                    thread_id: thread,
                });
            }
            link(identity, result);
        }
    }
    Ok(Outcome::Done(value, events))
}

/// The chat a launch made, `Some` if it becomes the friend's. T3 names it: a new chat, or for a
/// `clientRequestId` the friend sent before, the chat that launch made (the key is the
/// friend's own, see `scope_request_id`). Only a chat the mirror did not know when the call was
/// judged, at sequence `since`, can be new: the mirror may know it by the time the answer
/// arrives, from its creation's shell event, which comes after `since`. An earlier chat is the
/// answer to a retry: answered while the friend still sees it, never recorded again, since the
/// friend may have lost it in between (removing a friend drops the chats they started) and a
/// replayed key must not bring it back. Anything else, another project's chat included, is
/// refused.
fn launched(
    policy: &Policy,
    result: &Map<String, Value>,
    project: &ProjectId,
    since: u64,
) -> Result<Option<ThreadId>, Failure> {
    let thread = result
        .get("threadId")
        .and_then(Value::as_str)
        .filter(|id| is_canonical(id))
        .ok_or_else(Failure::unexpected)?;
    let in_project = result.get("projectId").and_then(Value::as_str) == Some(project.as_str())
        && policy
            .world
            .thread(thread)
            .is_none_or(|known| known.project_id == *project);
    if !in_project {
        return Err(Failure::unexpected());
    }
    if policy.project(project.as_str()).is_none() {
        return Err(Failure::project_not_found(project.as_str()));
    }
    match policy.world.known_since(thread) {
        Some(known) if known <= since => match policy.thread(thread) {
            Some(_) => Ok(None),
            None => Err(Failure::thread_not_found()),
        },
        _ => Ok(Some(ThreadId::new(thread))),
    }
}

impl Walk {
    /// A walk for the friend's page at `cursor` of `limit` rows, over T3's pages of the call
    /// forwarded with `arguments` under `grant`.
    pub(crate) fn new(
        cursor: usize,
        limit: usize,
        counts_all: bool,
        arguments: Value,
        grant: &Grant,
    ) -> Walk {
        Walk {
            cursor,
            limit,
            counts_all,
            arguments,
            grant: grant.clone(),
            pages: 0,
            upstream: 0,
            seen: 0,
            rows: Vec::new(),
        }
    }

    /// Takes the visible rows of T3's page, after which T3 has `more` (its `nextCursor`).
    fn step(
        mut self: Box<Walk>,
        policy: &Policy,
        visible: Vec<Value>,
        more: Option<&Value>,
    ) -> Result<Walked, Failure> {
        // Earlier pages were cut by the grant then: under another one the page would mix two
        // shares. Only the friend's own new chats leave what they see as it was.
        if !(self.grant == *policy.grant || self.grant.only_created_threads_added(policy.grant)) {
            return Err(Failure::denied(Denial::not_shared()));
        }
        let end = self.cursor.saturating_add(self.limit);
        for row in visible {
            if (self.cursor..end).contains(&self.seen) {
                self.rows.push(row);
            }
            self.seen += 1;
        }
        self.pages += 1;
        let upstream = match more {
            None | Some(Value::Null) => None,
            // T3's cursors move forward; one that does not would walk in circles.
            Some(next) => Some(
                next.as_u64()
                    .filter(|next| *next > self.upstream)
                    .ok_or_else(Failure::unexpected)?,
            ),
        };
        let next = |more: bool| if more { json!(end) } else { Value::Null };
        match upstream {
            None => Ok(Walked::Done(self.rows, next(end < self.seen), self.seen)),
            Some(_) if !self.counts_all && end < self.seen => {
                Ok(Walked::Done(self.rows, next(true), self.seen))
            }
            Some(_) if self.pages >= MAX_PAGES => Err(Failure::invalid(
                "There are too many to list at once here. Narrow the list: name a project, or filter it.",
            )),
            Some(upstream) => {
                self.upstream = upstream;
                self.arguments["cursor"] = json!(upstream);
                Ok(Walked::Next(self.arguments.clone(), self))
            }
        }
    }
}

/// Whether a `Project` row is of a shared project; if so, cut to what the friend gets. Its
/// scripts are left out: they are commands the host runs (on worktree creation, on settling,
/// for previews), and nothing a friend's agent can start them with.
fn shared_project(policy: &Policy, project: &mut Map<String, Value>) -> Result<bool, Failure> {
    let id = project
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(Failure::unexpected)?;
    let Some((info, _)) = policy.project(id) else {
        return Ok(false);
    };
    fields(project, &PROJECT, &PROJECT_OPTIONAL)?;
    project.insert("scripts".into(), json!([]));
    if let Some(favicon) = project.get("faviconPath") {
        let inside = favicon.as_str().is_some_and(|path| {
            policy
                .sandbox()
                .resolve_in(&info.workspace_root, path)
                .is_some()
        });
        if !inside {
            project.insert("faviconPath".into(), Value::Null);
        }
    }
    Ok(true)
}

/// A visible chat's row (a list item or a read's detail), with only the fields the app's shell
/// carries for it: no pull requests, no other machine's chat it was delegated from, no parent
/// or background child the friend cannot see, and the host's organisation only where the
/// friend may organize the chat (the shell's `ORGANIZE_THREAD_KEYS`).
fn thread_row(
    policy: &Policy,
    identity: &Identity,
    row: &mut Map<String, Value>,
    required: &[&str],
) -> Result<(), Failure> {
    fields(row, required, &THREAD_OPTIONAL)?;
    row.insert("linkedPullRequest".into(), Value::Null);
    let hidden = |value: Option<&Value>| -> Result<bool, Failure> {
        Ok(id(value)?.is_some_and(|id| policy.thread(id).is_none()))
    };
    if hidden(row.get("parentThreadId"))? {
        row.insert("parentThreadId".into(), Value::Null);
        row.insert("relationshipToParent".into(), Value::Null);
    }
    if let Some(tasks) = row
        .get_mut("pendingBackgroundTasks")
        .and_then(Value::as_array_mut)
    {
        for task in tasks.iter_mut().map(object) {
            let task = task?;
            fields(
                task,
                &["taskId", "kind"],
                &["description", "awaited", "childThreadId"],
            )?;
            if hidden(task.get("childThreadId"))? {
                task.remove("childThreadId");
            }
        }
    }
    let organizes = row
        .get("threadId")
        .and_then(Value::as_str)
        .and_then(|id| policy.thread(id))
        .is_some_and(|thread| thread.chat.access.stores(Cap::Organize));
    if !organizes {
        row.remove("pinned");
        row.insert("snoozed".into(), Value::Bool(false));
        row.insert("snoozedUntil".into(), Value::Null);
    }
    link(identity, row);
    Ok(())
}

/// Sets a row's `link` to its chat, or leaves it out (every tool's `link` is optional).
fn link(identity: &Identity, row: &mut Map<String, Value>) {
    let title = row.get("title").and_then(Value::as_str);
    let link = row
        .get("threadId")
        .and_then(Value::as_str)
        .and_then(|thread| thread_link(identity, thread, title));
    match link {
        Some(link) => row.insert("link".into(), Value::String(link)),
        None => row.remove("link"),
    };
}

/// T3's `formatThreadLink` for a chat of the environment the friend knows the host as
/// ([`Identity`]): `[title](t3-thread://v2/<environment>/<thread>)`, a chip their T3 Code opens
/// there. T3 writes hosted `app.t3.codes` links for MCP clients like the host's, which would
/// name the host's real environment. A thread id a Markdown destination cannot hold verbatim
/// would need T3's hosted form instead; such a chat gets no link.
pub(crate) fn thread_link(
    identity: &Identity,
    thread: &str,
    title: Option<&str>,
) -> Option<String> {
    let unsafe_char =
        |c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '\\');
    if thread.chars().any(unsafe_char) {
        return None;
    }
    let href = format!("t3-thread://v2/{}/{thread}", identity.environment_id);
    let label = title
        .unwrap_or_default()
        .replace(['[', ']', '\\', '\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(if label.is_empty() {
        format!("<{href}>")
    } else if href.contains(['(', ')']) {
        format!("[{label}](<{href}>)")
    } else {
        format!("[{label}]({href})")
    })
}

/// T3's error answer (`{code, message}`, `isError`), as the friend gets it: its code, with the
/// one message the proxy gives for that code (`Failure::fixed`), never T3's own text. T3's
/// messages echo what a call named (a guessed run id beside the chat it was looked for in), so
/// which of them came through would answer guesses about the host's chats, and some quote up
/// to 1000 characters of whatever failed; the app path passes no failure text either.
///
/// One text is passed as T3's template writes it, with nothing of the call's in it: a host
/// whose T3 predates `beforePosition` refuses `t3_thread_read`'s newest-page cursor, and the
/// friend's T3 Code retries without it only on that refusal (`refusesBeforePosition`, T3's
/// `apps/server/src/peer/PeerForwarding.ts`).
pub(crate) fn failure(expect: &Expect, text: &str) -> Failure {
    let reported: Value = serde_json::from_str(text).unwrap_or_default();
    let code = reported["code"]
        .as_str()
        .and_then(|code| FAILURES.iter().find(|(known, _)| *known == code))
        .map_or("orchestration_error", |(code, _)| code);
    let refuses_cursor = reported["message"].as_str().is_some_and(|message| {
        message.starts_with(BEFORE_POSITION_REFUSAL)
            && message.contains("\"beforePosition\"")
            && message.contains(". Accepted arguments: ")
    });
    if matches!(expect, Expect::Read(_)) && code == "invalid_request" && refuses_cursor {
        let accepted: Vec<&str> = Tool::ThreadRead
            .arguments()
            .iter()
            .copied()
            .filter(|argument| *argument != "beforePosition")
            .collect();
        return Failure::invalid(format!(
            "{BEFORE_POSITION_REFUSAL} \"beforePosition\". Accepted arguments: {}.",
            accepted.join(", ")
        ));
    }
    Failure::fixed(code)
}

/// How T3 (`advertisedArgumentsOnly`) starts refusing an argument of `t3_thread_read`.
const BEFORE_POSITION_REFUSAL: &str =
    "Invalid parameters for tool 't3_thread_read': Unknown argument";

/// Keeps `required` and `optional` fields only; T3's success schema requires the first.
fn fields(
    object: &mut Map<String, Value>,
    required: &[&str],
    optional: &[&str],
) -> Result<(), Failure> {
    if !required.iter().all(|key| object.contains_key(*key)) {
        return Err(Failure::unexpected());
    }
    object.retain(|key, _| required.contains(&key.as_str()) || optional.contains(&key.as_str()));
    Ok(())
}

/// A chat id a row names: a string, or nothing (absent or `null`); anything else is no id.
fn id(value: Option<&Value>) -> Result<Option<&str>, Failure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) => Ok(Some(id)),
        Some(_) => Err(Failure::unexpected()),
    }
}

fn object(value: &mut Value) -> Result<&mut Map<String, Value>, Failure> {
    value.as_object_mut().ok_or_else(Failure::unexpected)
}

fn rows<'v>(result: &'v mut Map<String, Value>, key: &str) -> Result<&'v mut Vec<Value>, Failure> {
    result
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .ok_or_else(Failure::unexpected)
}

/// The answer is about the chat the call named.
fn same_thread(result: &Map<String, Value>, thread: &ThreadId) -> Result<(), Failure> {
    if result.get("threadId").and_then(Value::as_str) == Some(thread.as_str()) {
        Ok(())
    } else {
        Err(Failure::unexpected())
    }
}

/// A path the friend sees, or `null`.
fn confined(policy: &Policy, path: Option<&Value>) -> Value {
    match path.and_then(Value::as_str) {
        Some(path) if policy.sandbox().resolve(path).is_some() => Value::String(path.to_owned()),
        _ => Value::Null,
    }
}
