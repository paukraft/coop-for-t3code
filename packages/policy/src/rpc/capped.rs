//! RPCs a capability gates (`CappedRpc`): direct file writes and Git. Each request is resolved
//! to the one project everything it names belongs to (its `cwd`, the paths below it, a chat it
//! names, a project id), and that project must grant the capability. Fields are allowlisted:
//! one T3 adds later is refused until reviewed here. What an answer hands the friend beyond
//! itself (a worktree they may move a chat into) must be provably new.

use super::checks::{
    malformed, object, opt_str_field, ref_name, str_field, visible_thread, writable,
    writable_thread,
};
use super::filter::Filter;
use super::request::{Action, Guard, Mine, Orphan};
use super::table::{CappedRpc, opens_pull_request, stacked_action};
use crate::git::{
    PROJECT_FILE, holds_repository, in_hooks_dir, in_or_completes_git_dir, is_git_metadata_name,
    names,
};
use crate::grant::Cap;
use crate::ids::{ProjectId, ThreadId};
use crate::policy::{Denial, Policy};
use crate::sandbox::{RootKind, canonical_path};
use crate::scope::Scope;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn authorize(
    policy: &Policy,
    rpc: CappedRpc,
    payload: &mut Value,
    mine: &Mine,
) -> Result<Action, Denial> {
    use CappedRpc::*;
    let cap = rpc.cap();
    match rpc {
        WriteFile => write_file(policy, payload),
        CreateRef => {
            let repo = repository(policy, payload, &["cwd", "refName", "switchRef"], cap)?;
            ref_name(payload, "refName")?;
            opt_bool(payload, "switchRef")?;
            Ok(repo.forward(Filter::None))
        }
        SwitchRef => {
            let repo = repository(policy, payload, &["cwd", "refName"], cap)?;
            ref_name(payload, "refName")?;
            Ok(repo.forward(Filter::None))
        }
        CreateWorktree => {
            let keys = ["cwd", "refName", "newRefName", "baseRefName", "path"];
            let repo = repository(policy, payload, &keys, cap)?;
            ref_name(payload, "refName")?;
            for key in ["newRefName", "baseRefName"] {
                if payload.get(key).is_some() {
                    ref_name(payload, key)?;
                }
            }
            // T3 picks a fresh folder in its worktrees folder; a path named here could be
            // anywhere, an existing checkout among them.
            if payload.get("path") != Some(&Value::Null) {
                return Err(Denial::path(Scope::SourceControlWrite));
            }
            let filter = Filter::Worktree {
                project: repo.project.clone(),
            };
            Ok(repo.forward(filter))
        }
        RemoveWorktree => {
            let repo = repository(policy, payload, &["cwd", "path", "force"], cap)?;
            let path = str_field(payload, "path")?;
            // A chat's worktree, never a workspace. Forcing discards uncommitted work in it: only
            // once the friend deleted the chats that alone used it, as T3 Code then does.
            if let Some(orphan) = orphaned(policy, mine, &repo.project, path) {
                // Deleting its chat is still the friend's.
                let lineage: Vec<&str> = orphan.lineage.iter().map(ThreadId::as_str).collect();
                let deletes = policy
                    .grant
                    .chat(repo.project.as_str(), &lineage)
                    .is_some_and(|chat| chat.access.stores(Cap::Delete));
                if !deletes {
                    return Err(Denial::capability(Cap::Delete));
                }
            } else if opt_bool(payload, "force")? == Some(true) {
                return Err(Denial::unavailable(Scope::SourceControlWrite));
            } else {
                match policy.sandbox().exclusive_root(path) {
                    Some((_, project, RootKind::Worktree)) if *project == repo.project => {}
                    _ => return Err(Denial::path(Scope::SourceControlWrite)),
                }
            }
            Ok(repo.forward(Filter::None))
        }
        Init => {
            object_with(payload, &["cwd", "kind"])?;
            opt_str_field(payload, "kind")?;
            let (dir, project) = project_dir(policy, payload, cap)?;
            // A project's own folder, never a folder inside it or a chat's worktree.
            match policy.sandbox().exclusive_root(str_field(payload, "cwd")?) {
                Some((_, owner, RootKind::Workspace)) if *owner == project => {}
                _ => return Err(not_a_repository()),
            }
            Ok(capped(project, cap, vec![dir], Filter::None))
        }
        CancelWorktreeSetup => {
            object_with(payload, &["threadId"])?;
            // Cancelling fails the chat's prepared run and deletes its new worktree and branch.
            let access = writable_thread(policy, payload, "threadId")?;
            policy.require_on(&access, cap)?;
            Ok(capped(
                access.project_id.clone(),
                cap,
                Vec::new(),
                Filter::None,
            ))
        }
        StackedAction => stacked(policy, payload),
        Pull => {
            let repo = repository(policy, payload, &["cwd"], cap)?;
            Ok(repo.forward(Filter::None))
        }
        // T3's checkout dialog looks the pull request up before it offers to prepare it. The
        // answer is the `pullRequest` preparing it answers too.
        ResolvePullRequest => {
            let repo = repository(policy, payload, &["cwd", "reference"], cap)?;
            pull_request_number(policy, &repo, payload)?;
            Ok(repo.forward(Filter::None))
        }
        PreparePullRequestThread => {
            let keys = ["cwd", "reference", "mode", "threadId"];
            let repo = repository(policy, payload, &keys, cap)?;
            pull_request_number(policy, &repo, payload)?;
            // In worktree mode T3 reuses whichever worktree has the pull request's branch (or a
            // branch of its name) checked out, a hidden chat's too: it would reset that checkout,
            // run the setup script there and name it to the friend.
            match payload["mode"].as_str() {
                Some("local") => {}
                Some("worktree") => {
                    return Err(Denial::new(
                        Scope::SourceControlWrite,
                        "Check pull requests out locally: a worktree could be another chat's.",
                    ));
                }
                _ => return Err(malformed()),
            }
            // Local mode never touches the chat: T3 uses it only for a worktree's setup script.
            if payload.get("threadId").is_some() {
                repo.owns_chat(visible_thread(policy, payload, "threadId")?.project_id)?;
            }
            Ok(repo.forward(Filter::None))
        }
    }
}

/// Forges whose pull request numbers T3 looks up in the `cwd`'s repository alone. Azure DevOps
/// numbers run across the organization, and T3 looks them up there. T3 picks the forge from
/// `origin`, so a project known only by another remote has no forge here.
const REPOSITORY_SCOPED_FORGES: [&str; 4] = ["github", "gitlab", "bitbucket", "forgejo"];

/// A number in this repository's own forge. T3 also takes a URL, which can name a pull request
/// of any repository the host's account reaches.
fn pull_request_number(policy: &Policy, repo: &Repository, payload: &Value) -> Result<(), Denial> {
    let forge = policy
        .world
        .project(repo.project.as_str())
        .and_then(|project| project.forge.as_deref());
    if !forge.is_some_and(|forge| REPOSITORY_SCOPED_FORGES.contains(&forge)) {
        return Err(Denial::new(
            Scope::SourceControlWrite,
            "Pull requests can't be looked up by number for this repository's host.",
        ));
    }
    let reference = str_field(payload, "reference")?;
    let number = reference.strip_prefix('#').unwrap_or(reference);
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Denial::new(
            Scope::SourceControlWrite,
            "Name the pull request by its number.",
        ));
    }
    Ok(())
}

/// A worktree of `project`'s chats that this socket deleted, which no other chat and no project
/// has come to use since.
fn orphaned<'m>(
    policy: &Policy,
    mine: &'m Mine,
    project: &ProjectId,
    path: &str,
) -> Option<&'m Orphan> {
    canonical_path(path)
        .and_then(|path| mine.orphans.get(&path))
        .filter(|orphan| {
            orphan.project == *project
                && policy
                    .sandbox()
                    .claims_nothing_but(&orphan.path, &orphan.threads)
        })
}

/// `projects.writeFile`: a file of one project, never in Git's metadata or a git directory
/// under another name, never the repository's hooks folder (hooks run on the next commit or
/// checkout) and never a root's `t3.json` (its scripts run on the host). Names are compared as
/// the host's filesystems fold them.
fn write_file(policy: &Policy, payload: &Value) -> Result<Action, Denial> {
    object_with(payload, &["cwd", "relativePath", "contents"])?;
    payload["contents"].as_str().ok_or_else(malformed)?;
    let (dir, project) = project_dir(policy, payload, Cap::Files)?;
    let relative = str_field(payload, "relativePath")?;
    let outside = || Denial::path(Scope::FilesystemWrite);
    if Path::new(relative).is_absolute() {
        return Err(outside());
    }
    let sandbox = policy.sandbox();
    let file = sandbox
        .resolve_in(str_field(payload, "cwd")?, relative)
        .ok_or_else(outside)?;
    if sandbox.owner(&file) != Some(&project) {
        return Err(outside());
    }
    let named = relative.split(['/', '\\']).any(is_git_metadata_name);
    let resolved = file
        .iter()
        .any(|part| is_git_metadata_name(&part.to_string_lossy()));
    if named || resolved || in_or_completes_git_dir(&file) {
        return Err(protected("Git's own files"));
    }
    let project_file = file
        .file_name()
        .is_some_and(|name| names(&name.to_string_lossy(), PROJECT_FILE));
    if project_file && file.parent().is_some_and(|parent| sandbox.is_root(parent)) {
        return Err(protected("a project's t3.json"));
    }
    if sandbox
        .work_tree_top(&file)
        .is_none_or(|top| in_hooks_dir(&file, &top))
    {
        return Err(protected("the repository's hooks"));
    }
    Ok(capped(project, Cap::Files, vec![dir, file], Filter::None))
}

fn protected(what: &str) -> Denial {
    Denial::new(
        Scope::FilesystemWrite,
        format!("Friends can't write {what}: they run code on the host."),
    )
}

/// `git.runStackedAction`: commit, and with push access push and open pull requests.
fn stacked(policy: &Policy, payload: &mut Value) -> Result<Action, Denial> {
    let keys = [
        "actionId",
        "cwd",
        "action",
        "commitMessage",
        "featureBranch",
        "filePaths",
        "threadId",
        "projectId",
    ];
    let action = payload["action"].as_str().ok_or_else(malformed)?;
    let cap = stacked_action(action).ok_or_else(malformed)?;
    let repo = repository(policy, payload, &keys, cap)?;
    str_field(payload, "actionId")?;
    opt_bool(payload, "featureBranch")?;
    if payload.get("commitMessage").is_some() {
        payload["commitMessage"].as_str().ok_or_else(malformed)?;
    }
    if let Some(project) = opt_str_field(payload, "projectId")? {
        repo.owns_project(project)?;
    }
    // A pull request it opens is linked to this chat, a change to it: only to a chat the friend
    // may write. Otherwise the chat is dropped and the project named instead (T3 reads its
    // settings and refreshes its pull requests by either).
    let mut unlink = false;
    if payload.get("threadId").is_some() {
        let chat = visible_thread(policy, payload, "threadId")?;
        repo.owns_chat(chat.project_id)?;
        unlink = opens_pull_request(action) && !writable(&chat);
    }
    // Repository-relative (`:(top,literal)`), and the repository is `cwd` (see `repository`).
    if let Some(files) = payload.get("filePaths") {
        let files = files
            .as_array()
            .filter(|f| !f.is_empty())
            .ok_or_else(malformed)?;
        let cwd = str_field(payload, "cwd")?;
        let sandbox = policy.sandbox();
        for file in files {
            let file = file.as_str().ok_or_else(malformed)?;
            let resolved = sandbox
                .resolve_in(cwd, file)
                .filter(|_| !Path::new(file).is_absolute())
                .ok_or_else(|| Denial::path(Scope::SourceControlWrite))?;
            if sandbox.owner(&resolved) != Some(&repo.project) {
                return Err(Denial::path(Scope::SourceControlWrite));
            }
        }
    }
    if unlink {
        let fields = payload.as_object_mut().ok_or_else(malformed)?;
        fields.remove("threadId");
        fields
            .entry("projectId")
            .or_insert_with(|| repo.project.as_str().into());
    }
    Ok(repo.forward(Filter::None))
}

/// The repository a Git request works in, and the capability it needs there.
struct Repository {
    dir: PathBuf,
    project: ProjectId,
    cap: Cap,
}

impl Repository {
    fn forward(self, filter: Filter) -> Action {
        capped(self.project, self.cap, vec![self.dir], filter)
    }

    /// The same-project rule: everything a request names belongs to one project.
    fn owns_project(&self, project: &str) -> Result<(), Denial> {
        if self.project.as_str() == project {
            Ok(())
        } else {
            Err(Denial::not_shared())
        }
    }

    fn owns_chat(&self, project: &ProjectId) -> Result<(), Denial> {
        self.owns_project(project.as_str())
    }
}

/// `cwd` of a Git request, with only `keys` in the request: the root of a project's workspace
/// or of one of its chats' worktrees that holds a whole repository of that project alone. Git
/// works on the whole repository whatever folder it starts in (status paths are relative to its
/// top, a commit takes every change), so a folder inside a repository, or one holding another
/// project's folder, would reach beyond the share.
fn repository(
    policy: &Policy,
    payload: &Value,
    keys: &[&str],
    cap: Cap,
) -> Result<Repository, Denial> {
    object_with(payload, keys)?;
    let (dir, project) = project_dir(policy, payload, cap)?;
    match policy.sandbox().exclusive_root(str_field(payload, "cwd")?) {
        Some((root, owner, _)) if *owner == project && holds_repository(&root) => {
            Ok(Repository { dir, project, cap })
        }
        _ => Err(not_a_repository()),
    }
}

fn not_a_repository() -> Denial {
    Denial::new(
        Scope::SourceControlWrite,
        "Git works only at the root of a shared project or chat worktree that is its own repository.",
    )
}

/// Forwarded while `project` grants `cap` and the canonical `paths` stay its own.
fn capped(project: ProjectId, cap: Cap, paths: Vec<PathBuf>, filter: Filter) -> Action {
    Action::Forward {
        filter,
        guard: Guard::Cap {
            project,
            cap,
            paths,
        },
    }
}

/// `cwd`, inside the sandbox, and the project it belongs to, which must grant `cap`.
fn project_dir(policy: &Policy, payload: &Value, cap: Cap) -> Result<(PathBuf, ProjectId), Denial> {
    let sandbox = policy.sandbox();
    let outside = || Denial::path(cap.scope());
    let dir = sandbox
        .resolve(str_field(payload, "cwd")?)
        .ok_or_else(outside)?;
    let project = sandbox.owner(&dir).ok_or_else(outside)?.clone();
    policy.require(project.as_str(), cap)?;
    Ok((dir, project))
}

/// An object with no fields but `keys`.
fn object_with(payload: &Value, keys: &[&str]) -> Result<(), Denial> {
    if object(payload)?.keys().all(|k| keys.contains(&k.as_str())) {
        Ok(())
    } else {
        Err(malformed())
    }
}

fn opt_bool(payload: &Value, key: &str) -> Result<Option<bool>, Denial> {
    match payload.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or_else(malformed),
    }
}
