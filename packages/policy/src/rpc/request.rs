//! The per-RPC rules: whether a friend's request may go on, rewritten how, and what of its
//! answer they then see.

use super::capped;
use super::checks::{
    attachments, cap_model_options, cap_runtime_mode, creation_fields, malformed, message_context,
    new_chats, new_thread_id, object, opt_str_field, run_may_start, str_field, workspace_strategy,
    writable_thread,
};
use super::commands::{CommandDecision, authorize_command};
use super::fields::{keep_context, keep_in, keep_known, keep_model_selection};
use super::filter::Filter;
use super::repository::{GitAnswer, git_answer};
use super::table::Rpc;
use crate::git::repository_top;
use crate::grant::{Cap, Preset, TerminalAccess};
use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::policy::{Denial, Policy};
use crate::sandbox::{host_drive_path, named_folder};
use crate::scope::Scope;
use crate::shell::ShellView;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(crate) enum Action {
    Forward {
        filter: Filter,
        guard: Guard,
    },
    Answer(Value),
    /// A stream the proxy answers itself: these values, then its end.
    Stream(Vec<Value>),
}

/// What T3 made on this socket's requests, which only this socket may then use.
#[derive(Debug, Default)]
pub(crate) struct Mine {
    /// Attachments it started uploading: the only ones it may delete.
    pub uploads: HashSet<String>,
    /// Worktrees T3 created for it, by canonical path, with the project they were made from: a
    /// chat of that project may move into one.
    pub worktrees: HashMap<PathBuf, ProjectId>,
    /// Worktrees of chats it deleted, by canonical path: T3 Code then removes them.
    pub orphans: HashMap<PathBuf, Orphan>,
}

/// The worktree of chats a friend deleted (a chat and its side chats), which only they used
/// when deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Orphan {
    pub path: PathBuf,
    pub project: ProjectId,
    pub threads: HashSet<ThreadId>,
    /// The deleted chat and the chats it was nested in: who may delete it, kept since it is gone.
    pub lineage: Vec<ThreadId>,
}

/// Re-checked against the current grant for every chunk and the final answer, so a share
/// revoked mid-stream stops the stream, and for every use of a URL minted for the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Guard {
    Always,
    Thread(ThreadId),
    Terminal(Option<ThreadId>, TerminalAccess),
    /// Canonical paths the request resolved to.
    Paths(Vec<PathBuf>),
    Attachment(String),
    /// Some shared project takes messages.
    MaySend,
    /// The project still grants the capability, and the canonical paths are still inside.
    Cap {
        project: ProjectId,
        cap: Cap,
        paths: Vec<PathBuf>,
    },
}

impl Guard {
    pub(crate) fn check(&self, policy: &Policy) -> Result<(), Denial> {
        let holds = match self {
            Guard::Always => true,
            Guard::Thread(thread) => policy.thread(thread.as_str()).is_some(),
            Guard::Terminal(thread, level) => {
                if thread
                    .as_ref()
                    .is_some_and(|t| policy.thread(t.as_str()).is_none())
                {
                    return Err(Denial::not_shared());
                }
                !policy.grant.paused && policy.grant.terminal >= *level
            }
            Guard::Paths(paths) => {
                let sandbox = policy.sandbox();
                paths.iter().all(|p| sandbox.holds(p))
            }
            Guard::Attachment(id) => policy.attachment_allowed(id),
            Guard::MaySend => policy.shared_projects().any(|p| {
                policy
                    .grant
                    .project(p.id.as_str())
                    .is_some_and(|g| g.most().preset >= Preset::Reply)
            }),
            Guard::Cap {
                project,
                cap,
                paths,
            } => {
                policy.require(project.as_str(), *cap)?;
                let sandbox = policy.sandbox();
                paths.iter().all(|p| sandbox.owner(p) == Some(project))
            }
        };
        if holds {
            return Ok(());
        }
        Err(match self {
            Guard::Paths(_) => Denial::path(Scope::FilesystemRead),
            Guard::Cap { cap, .. } => Denial::path(cap.scope()),
            Guard::Terminal(_, level) => terminal_denial(*level),
            Guard::MaySend => Denial::read_only(),
            Guard::Always | Guard::Thread(_) | Guard::Attachment(_) => Denial::not_shared(),
        })
    }
}

fn terminal_denial(level: TerminalAccess) -> Denial {
    let scope = if level >= TerminalAccess::Control {
        Scope::TerminalOperate
    } else {
        Scope::TerminalRead
    };
    Denial::unavailable(scope)
}

fn forward(filter: Filter, guard: Guard) -> Result<Action, Denial> {
    Ok(Action::Forward { filter, guard })
}

/// Forwards under a guard that must hold now.
fn guarded(policy: &Policy, filter: Filter, guard: Guard) -> Result<Action, Denial> {
    guard.check(policy)?;
    forward(filter, guard)
}

pub(crate) fn authorize(
    policy: &Policy,
    rpc: Rpc,
    payload: &mut Value,
    mine: &Mine,
) -> Result<Action, Denial> {
    use Rpc::*;
    keep_known(rpc, payload);
    match rpc {
        ServerProbe => forward(Filter::None, Guard::Always),
        ServerGetConfig => forward(Filter::Config, Guard::Always),
        SubscribeServerConfig => forward(Filter::ConfigStream, Guard::Always),
        SubscribeServerLifecycle => forward(Filter::Lifecycle, Guard::Always),
        SubscribeShell => {
            object(payload)?;
            forward(Filter::Shell(ShellView::default()), Guard::Always)
        }
        GetArchivedShellSnapshot => forward(Filter::ArchivedShell, Guard::Always),
        SearchThreads => {
            object(payload)?;
            // A search scoped to projects stays within the shared ones among them.
            if let Some(ids) = payload.get_mut("projectIds") {
                let ids = ids.as_array_mut().ok_or_else(malformed)?;
                ids.retain(|id| id.as_str().is_some_and(|id| policy.project(id).is_some()));
                if ids.is_empty() {
                    return Ok(Action::Answer(json!({"matches": []})));
                }
            }
            forward(Filter::SearchThreads, Guard::Always)
        }
        GetThreadTitles | GetThreadLinkMetadata => {
            let ids = payload["threadIds"].as_array_mut().ok_or_else(malformed)?;
            ids.retain(|id| id.as_str().is_some_and(|id| policy.thread(id).is_some()));
            if ids.is_empty() {
                return Ok(Action::Answer(json!({})));
            }
            forward(Filter::ThreadRecord, Guard::Always)
        }
        SubscribeTerminalMetadata => {
            object(payload)?;
            guarded(
                policy,
                Filter::TerminalMetadata,
                Guard::Terminal(None, TerminalAccess::View),
            )
        }
        SubscribeDiscoveredLocalServers => {
            object(payload)?;
            forward(Filter::LocalServers, Guard::Always)
        }
        SubscribePreviewEvents => forward(Filter::PreviewEvents, Guard::Always),

        SubscribeThread
        | GetThreadProjection
        | GetTurnItem
        | SubscribeCommandOutput
        | SubscribePromptSuggestion
        | SearchThread
        | SearchThreadStream
        | GetNativeChildWork
        | PreviewList
        | SubscribeWorktreeSetup
        | McpAppsToolInfo
        | McpAppsReadResource => forward(
            Filter::None,
            thread_guard(policy, payload, Preset::ReadOnly)?,
        ),
        // A chat's diffs cover the whole repository its folder is in.
        GetTurnDiff | GetFullThreadDiff => {
            let guard = thread_guard(policy, payload, Preset::ReadOnly)?;
            let cwd = policy
                .thread_cwd(str_field(payload, "threadId")?)
                .and_then(|cwd| policy.sandbox().resolve(cwd))
                .ok_or_else(Denial::not_shared)?;
            let base = git_base(&cwd)?;
            forward(git_answer(&base, GitAnswer::TurnDiff), guard)
        }
        GetThreadFamily => forward(
            Filter::ThreadFamily,
            thread_guard(policy, payload, Preset::ReadOnly)?,
        ),
        StopWorkflow | ForceStopThread => {
            forward(Filter::None, thread_guard(policy, payload, Preset::Reply)?)
        }
        // App tools act for the agent without any approval it would ask for.
        McpAppsCallTool => {
            let guard = thread_guard(policy, payload, Preset::Reply)?;
            no_approval_cap(policy, payload, "threadId")?;
            forward(Filter::None, guard)
        }
        McpAppsUpdateModelContext => {
            let guard = thread_guard(policy, payload, Preset::Reply)?;
            writable_thread(policy, payload, "conversationThreadId")?;
            no_approval_cap(policy, payload, "threadId")?;
            no_approval_cap(policy, payload, "conversationThreadId")?;
            forward(Filter::None, guard)
        }
        AssetsPersistChatAttachments => {
            let guard = thread_guard(policy, payload, Preset::Reply)?;
            attachments(policy, payload.get("attachments"))?;
            forward(Filter::None, guard)
        }

        TerminalObserve => terminal(policy, payload, TerminalAccess::View),
        TerminalOpen | TerminalAttach => {
            let mut paths = Paths::read(policy);
            for key in ["cwd", "worktreePath"] {
                if let Some(path) = opt_str_field(payload, key)? {
                    paths.absolute(path)?;
                }
            }
            terminal(policy, payload, TerminalAccess::Control)
        }
        TerminalWrite | TerminalResize | TerminalClear | TerminalClose => {
            terminal(policy, payload, TerminalAccess::Control)
        }

        ProjectsListEntries => {
            let mut paths = Paths::read(policy);
            let cwd = paths.cwd(payload)?;
            // T3 Code lists the root as `""`.
            if payload["directoryPath"] != ""
                && let Some(dir) = opt_str_field(payload, "directoryPath")?
            {
                paths.within(cwd, dir)?;
            }
            forward(entries(cwd, "entries"), paths.guard())
        }
        ProjectsListIgnoredFiles | ProjectsSearchContents | ProjectsSearchEntries => {
            let mut paths = Paths::read(policy);
            let cwd = paths.cwd(payload)?;
            let list = match rpc {
                ProjectsListIgnoredFiles => "files",
                ProjectsSearchContents => "matches",
                _ => "entries",
            };
            forward(entries(cwd, list), paths.guard())
        }
        // Branch names and commit subjects of the whole repository are the host's to show.
        SubscribeVcsBranch | VcsRefreshBranch | ReviewGetBranchCommits => {
            let mut paths = Paths::read(policy);
            paths.cwd(payload)?;
            forward(Filter::None, paths.guard())
        }
        SubscribeVcsStatus | VcsRefreshStatus | VcsListRefs => {
            let answer = match rpc {
                SubscribeVcsStatus => GitAnswer::StatusEvents,
                VcsRefreshStatus => GitAnswer::Status,
                _ => GitAnswer::Refs,
            };
            let mut paths = Paths::read(policy);
            let base = paths.git_base(payload)?;
            forward(git_answer(&base, answer), paths.guard())
        }
        ProjectsReadFile => {
            let mut paths = Paths::read(policy);
            let cwd = paths.cwd(payload)?;
            paths.file(
                Some(cwd),
                &host_drive_path(str_field(payload, "relativePath")?),
            )?;
            forward(Filter::None, paths.guard())
        }
        FilesystemBrowse => {
            let mut paths = Paths::read(policy);
            paths.listing(str_field(payload, "partialPath")?)?;
            forward(Filter::Browse, paths.guard())
        }
        FilesystemGetMetadata => metadata(policy, payload),
        // File paths of a diff start at the top of the repository (`:(top)` pathspecs,
        // `<rev>:<path>`), which for a project inside a larger repository lies above `cwd`.
        ReviewGetDiffPreview => {
            let mut paths = Paths::read(policy);
            let top = paths.git_base(payload)?;
            if let Some(file) = payload.get("file") {
                paths.within(&top, str_field(file, "path")?)?;
                if let Some(previous) = opt_str_field(file, "previousPath")? {
                    paths.within(&top, previous)?;
                }
            }
            let filter = git_answer(&top, GitAnswer::DiffPreview);
            forward(filter, paths.guard())
        }
        ReviewGetDiffFileContents => {
            let mut paths = Paths::read(policy);
            let top = paths.git_base(payload)?;
            paths.within(&top, str_field(payload, "oldPath")?)?;
            paths.within(&top, str_field(payload, "newPath")?)?;
            // T3 reads a working tree's old side at `<baseRef>:<oldPath>` unchecked, and a tree
            // there would read the path from anywhere in the repository. T3 itself sends `HEAD`.
            if payload["sourceKind"] == "working-tree"
                && !matches!(opt_str_field(payload, "baseRef")?, None | Some("HEAD"))
            {
                return Err(Denial::path(Scope::FilesystemRead));
            }
            forward(Filter::None, paths.guard())
        }
        GetWorktreeThreadIds => {
            let mut paths = Paths::read(policy);
            paths.absolute(str_field(payload, "worktreePath")?)?;
            forward(Filter::WorktreeThreadIds, paths.guard())
        }
        // Nothing of the host's server reaches a friend who is held off.
        ServerRefreshProviders if policy.grant.paused => {
            Ok(Action::Answer(json!({"providers": []})))
        }
        ServerRefreshProviders => {
            let mut paths = Paths::read(policy);
            if let Some(cwd) = opt_str_field(payload, "cwd")? {
                paths.absolute(cwd)?;
            }
            forward(Filter::Providers, paths.guard())
        }
        AssetsCreateUrl => asset_url(policy, &payload["resource"]),

        DispatchCommand => match authorize_command(policy, payload, mine)? {
            CommandDecision::Absorb => {
                Ok(Action::Answer(json!({"sequence": policy.world.sequence()})))
            }
            CommandDecision::Forward {
                created: Some((project, thread)),
            } => forward(Filter::Created { project, thread }, Guard::Always),
            CommandDecision::Forward { created: None }
            | CommandDecision::Delete { orphan: None } => forward(Filter::None, Guard::Always),
            CommandDecision::Delete {
                orphan: Some(orphan),
            } => forward(Filter::Deleted(orphan), Guard::Always),
        },
        LaunchThread => launch_thread(policy, payload),
        AttachmentsCreateUploadUrl => {
            object(payload)?;
            guarded(policy, Filter::UploadUrl, Guard::MaySend)
        }
        AttachmentsDelete => {
            // Only uploads this socket started: deleting is never reading.
            if !mine.uploads.contains(str_field(payload, "attachmentId")?) {
                return Err(Denial::not_shared());
            }
            forward(Filter::None, Guard::Always)
        }
        Report => Ok(Action::Answer(Value::Null)),
        // A friend who is held off is no client of the host's T3 Code.
        ReportActivity if policy.grant.paused => Ok(Action::Answer(Value::Null)),
        // The friend counts as a client in front of the host's T3 Code; the background scopes
        // they name (the host's paths, threads, providers) do not reach it.
        ReportActivity => {
            payload
                .as_object_mut()
                .ok_or_else(malformed)?
                .insert("scopes".into(), json!([]));
            forward(Filter::None, Guard::Always)
        }
        ScheduledTasksSubscribe => Ok(Action::Stream(vec![json!({"tasks": []})])),
        Capped(rpc) => capped::authorize(policy, rpc, payload, mine),
        Blocked(scope) => Err(Denial::unavailable(scope)),
    }
}

/// T3's `FILESYSTEM_METADATA_BATCH_LIMIT`.
const MAX_METADATA_PATHS: usize = 64;

/// `filesystem.getMetadata`: T3 Code batches the paths of every file chip and icon a session
/// shows, the friend's own machine's among them. A path outside the share is answered here as
/// T3 answers a missing one (`null`) and never reaches T3; the rest go on, and the answers are
/// merged back in the order asked.
fn metadata(policy: &Policy, payload: &mut Value) -> Result<Action, Denial> {
    let list = payload["paths"]
        .as_array()
        .filter(|l| !l.is_empty() && l.len() <= MAX_METADATA_PATHS)
        .ok_or_else(malformed)?;
    let mut paths = Paths::read(policy);
    let mut inside = Vec::new();
    let mut slots = Vec::with_capacity(list.len());
    for path in list {
        let path = path
            .as_str()
            .filter(|p| is_canonical(p))
            .ok_or_else(malformed)?;
        let slot = paths.file(None, &host_drive_path(path)).is_ok().then(|| {
            inside.push(json!(path));
            inside.len() - 1
        });
        slots.push(slot);
    }
    if inside.is_empty() {
        return Ok(Action::Answer(
            json!({"entries": vec![Value::Null; slots.len()]}),
        ));
    }
    payload["paths"] = Value::Array(inside);
    forward(Filter::Metadata(slots), paths.guard())
}

/// Where Git starts the paths of a request in `dir` (canonical): the top of the repository it
/// is in (`:(top)` pathspecs, `<rev>:<path>`, status and diff paths), or `dir` outside any.
fn git_base(dir: &Path) -> Result<String, Denial> {
    repository_top(dir)
        .unwrap_or(dir)
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| Denial::path(Scope::FilesystemRead))
}

/// What a listing or search of `cwd` shows: its `list` entries inside the share.
fn entries(cwd: &str, list: &'static str) -> Filter {
    Filter::Entries {
        cwd: cwd.to_owned(),
        list,
    }
}

/// That the approval cap does not hold the thread named by `key`.
fn no_approval_cap(policy: &Policy, payload: &Value, key: &str) -> Result<(), Denial> {
    if policy.thread_requires_approval(str_field(payload, key)?) {
        Err(Denial::approval_required())
    } else {
        Ok(())
    }
}

fn thread_guard(policy: &Policy, payload: &Value, needs: Preset) -> Result<Guard, Denial> {
    let thread = str_field(payload, "threadId")?;
    let access = policy.thread(thread).ok_or_else(Denial::not_shared)?;
    if access.chat.access.preset < needs {
        return Err(Denial::read_only());
    }
    Ok(Guard::Thread(ThreadId::new(thread)))
}

fn terminal(policy: &Policy, payload: &Value, level: TerminalAccess) -> Result<Action, Denial> {
    let thread = ThreadId::new(str_field(payload, "threadId")?);
    guarded(policy, Filter::None, Guard::Terminal(Some(thread), level))
}

fn launch_thread(policy: &Policy, payload: &mut Value) -> Result<Action, Denial> {
    object(payload)?;
    keep_model_selection(payload);
    let message_fields = ["messageId", "text", "context", "attachments"];
    keep_in(payload, "initialMessage", &message_fields);
    if let Some(message) = payload.get_mut("initialMessage") {
        keep_context(message);
    }
    creation_fields(payload)?;
    let project = ProjectId::new(str_field(payload, "projectId")?);
    let (info, _) = policy
        .project(project.as_str())
        .ok_or_else(Denial::not_shared)?;
    let existing = payload.get("reuseExistingThread") == Some(&Value::Bool(true));
    let thread = if existing {
        // The first message of a thread that already exists: a reply there.
        let access = writable_thread(policy, payload, "threadId")?;
        if *access.project_id != project {
            return Err(Denial::not_shared());
        }
        let thread = str_field(payload, "threadId")?;
        run_may_start(policy, thread)?;
        ThreadId::new(thread)
    } else {
        new_chats(policy, &project)?;
        // Without an id T3 may hand back an earlier launch's thread for a repeated command id.
        new_thread_id(policy, payload, "threadId")?
    };
    workspace_strategy(policy, &project, payload.get("workspaceStrategy"))?;
    let held = existing.then_some(thread.as_str());
    cap_model_options(policy, &project, held, payload.get_mut("modelSelection"))?;
    let message = &payload["initialMessage"];
    attachments(policy, message.get("attachments"))?;
    let cwd = policy
        .thread_cwd(thread.as_str())
        .unwrap_or(&info.workspace_root);
    message_context(policy, cwd, message.get("context"))?;
    cap_runtime_mode(policy, &project, held, payload)?;
    forward(
        Filter::Launch {
            project,
            thread,
            new: !existing,
        },
        Guard::Always,
    )
}

fn asset_url(policy: &Policy, resource: &Value) -> Result<Action, Denial> {
    let mut paths = Paths::read(policy);
    let mut page = None;
    let guard = match resource["_tag"].as_str() {
        Some("workspace-file") => {
            let thread = str_field(resource, "threadId")?;
            let cwd = policy.thread_cwd(thread).ok_or_else(Denial::not_shared)?;
            // T3 maps a media file's drive path, never a workspace file's.
            let path = str_field(resource, "path")?;
            paths.file(Some(cwd), path)?;
            page = html_page(cwd, path);
            paths.guard()
        }
        Some("media-file") => {
            let thread = str_field(resource, "threadId")?;
            let cwd = policy.thread_cwd(thread).ok_or_else(Denial::not_shared)?;
            paths.file(Some(cwd), &host_drive_path(str_field(resource, "path")?))?;
            paths.guard()
        }
        Some("draft-workspace-file") => {
            let cwd = paths.cwd(resource)?;
            let path = host_drive_path(str_field(resource, "path")?);
            paths.file(Some(cwd), &path)?;
            // An absolute draft path is served as that one file.
            if !Path::new(path.as_ref()).is_absolute() {
                page = html_page(cwd, &path);
            }
            paths.guard()
        }
        Some("project-favicon") => {
            paths.cwd(resource)?;
            paths.guard()
        }
        Some("tool-output-image") => thread_guard(policy, resource, Preset::ReadOnly)?,
        Some("attachment") => {
            return guarded(
                policy,
                Filter::AssetUrl { page: None },
                Guard::Attachment(str_field(resource, "attachmentId")?.to_owned()),
            );
        }
        Some("environment-theme-background") if !policy.grant.paused => Guard::Always,
        // Native app icons read arbitrary app paths; forge media is fetched with the host's
        // forge credentials from a URL the caller names.
        _ => return Err(Denial::unavailable(Scope::FilesystemRead)),
    };
    forward(Filter::AssetUrl { page }, guard)
}

/// The folder of a workspace file T3 serves as an HTML page (its `workspace-file` claim, by
/// T3's `/\.html?$/i`), whose other files T3 then serves as the page's sub-resources.
fn html_page(cwd: &str, path: &str) -> Option<PathBuf> {
    let lower = path.to_ascii_lowercase();
    (lower.ends_with(".html") || lower.ends_with(".htm"))
        .then(|| named_folder(cwd, path))
        .flatten()
}

/// Collects the sandboxed paths a request reads.
struct Paths<'p, 'a> {
    policy: &'p Policy<'a>,
    resolved: Vec<PathBuf>,
}

impl<'p, 'a> Paths<'p, 'a> {
    fn read(policy: &'p Policy<'a>) -> Self {
        Paths {
            policy,
            resolved: Vec::new(),
        }
    }

    fn accept(&mut self, resolved: Option<PathBuf>) -> Result<(), Denial> {
        let resolved = resolved.ok_or_else(|| Denial::path(Scope::FilesystemRead))?;
        self.resolved.push(resolved);
        Ok(())
    }

    /// The request's `cwd`, which must itself be inside the sandbox.
    fn cwd<'v>(&mut self, payload: &'v Value) -> Result<&'v str, Denial> {
        let cwd = str_field(payload, "cwd")?;
        self.absolute(cwd)?;
        Ok(cwd)
    }

    fn absolute(&mut self, path: &str) -> Result<(), Denial> {
        self.accept(self.policy.sandbox().resolve(path))
    }

    fn within(&mut self, base: &str, path: &str) -> Result<(), Denial> {
        self.accept(self.policy.sandbox().resolve_in(base, path))
    }

    /// Where Git starts the paths of a request in its `cwd` (see [`git_base`]).
    fn git_base(&mut self, payload: &Value) -> Result<String, Denial> {
        self.cwd(payload)?;
        git_base(self.resolved.last().ok_or_else(malformed)?)
    }

    /// A file T3 opens as named (see `Sandbox::resolve_file`).
    fn file(&mut self, base: Option<&str>, path: &str) -> Result<(), Denial> {
        self.accept(self.policy.sandbox().resolve_file(base, path))
    }

    fn listing(&mut self, partial: &str) -> Result<(), Denial> {
        self.accept(self.policy.sandbox().resolve_listing_dir(partial))
    }

    fn guard(self) -> Guard {
        Guard::Paths(self.resolved)
    }
}
