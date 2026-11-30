//! Capabilities: each allowed where its project grants it, refused with its own
//! scope where not, and never reaching beyond the project it targets.

use super::*;
use crate::git::repository_top;
use crate::grant::test_support::{
    cap_all, edit_access, everything, grant_with, selected, share_dev_servers, with_access,
};
use crate::grant::{GitAccess, OrganizeAccess, ProjectAccess};
use crate::scope::{Scope, effective_scopes};

const DISPATCH: &str = "orchestration.dispatchCommand";

/// The fixture host with a repository in `shared`, and a chat of `p-shared` working in a
/// worktree of it.
fn host() -> Host {
    let mut host = Host::new();
    host.repository("shared");
    fs::create_dir_all(host.root.join("worktrees/feature")).unwrap();
    fs::write(host.root.join("worktrees/feature/.git"), "gitdir: x").unwrap();
    let mut worktree = fixtures::thread_shell("t-wt", "p-shared", None);
    worktree["worktreePath"] = json!(host.path("worktrees/feature"));
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 41, "location": "active", "thread": worktree}))
        .unwrap();
    host
}

/// Another project, not shared, inside `shared`.
fn nest(host: &mut Host) {
    fs::create_dir_all(host.root.join("shared/nested")).unwrap();
    let nested = fixtures::project_shell("p-nested", &host.path("shared/nested"));
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 40, "project": nested}))
        .unwrap();
}

fn grant(host: &mut Host, project: &str, access: ProjectAccess) {
    edit_access(&mut host.grant, project, |a| *a = access);
}

fn full() -> ProjectAccess {
    everything()
}

/// The error a refused request ends with.
fn refusal(host: &Host, tag: &str, payload: Value) -> Value {
    let (up, down) = send(host, &mut session(), tag, payload.clone());
    assert!(up.is_none(), "{tag} {payload} was forwarded");
    assert!(denied(&down[0]), "{tag} {payload}: {down:?}");
    down[0]["exit"]["cause"][0]["error"].clone()
}

fn refused_for(host: &Host, tag: &str, payload: Value, scope: Scope) {
    let error = refusal(host, tag, payload.clone());
    assert_eq!(
        error["requiredPermission"],
        scope.as_str(),
        "{tag} {payload}"
    );
}

fn command(kind: &str, thread: &str) -> Value {
    json!({"type": kind, "commandId": "c", "threadId": thread})
}

fn write(host: &Host, cwd: &str, relative: &str) -> Value {
    json!({"cwd": host.path(cwd), "relativePath": relative, "contents": "x"})
}

fn commit(host: &Host, action: &str) -> Value {
    json!({"actionId": "a", "cwd": host.path("shared"), "action": action, "commitMessage": "m"})
}

#[test]
fn organize_settles_archives_and_pins_where_granted() {
    let mut host = host();
    let organizing = [
        command("thread.settle", "t-shared"),
        command("thread.archive", "t-shared"),
        command("thread.unarchive", "t-shared"),
        json!({"type": "thread.snooze", "commandId": "c", "threadId": "t-shared", "snoozedUntil": "2030-01-01T00:00:00.000Z"}),
        json!({"type": "thread.pin", "commandId": "c", "threadId": "t-sub", "orderKey": "a"}),
        json!({"type": "thread.tag.set", "commandId": "c", "threadId": "t-shared", "tag": "x", "tagged": true}),
        json!({"type": "thread.unsettle", "commandId": "c", "threadId": "t-shared", "reason": "user"}),
    ];
    for cmd in &organizing {
        refused_for(&host, DISPATCH, cmd.clone(), Scope::OrchestrationOperate);
    }
    let error = refusal(&host, DISPATCH, organizing[0].clone());
    assert_eq!(
        error["message"],
        "Organizing chats isn't allowed in this project."
    );

    let tidy = ProjectAccess {
        organize: OrganizeAccess::Tidy,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", tidy);
    for cmd in &organizing {
        forwarded(&host, DISPATCH, cmd.clone());
    }
    // Only where granted, only visible chats, only the command's own fields.
    refused(&host, DISPATCH, command("thread.settle", "t-ro"));
    refused(&host, DISPATCH, command("thread.settle", "t-hidden"));
    refused(&host, DISPATCH, command("thread.settle", "t-unknown"));
    let mut extra = command("thread.settle", "t-shared");
    extra["projectId"] = json!("p-other");
    refused(&host, DISPATCH, extra);
    let mut run = command("thread.archive", "t-shared");
    run["expectedLatestRunId"] = json!("r");
    refused(&host, DISPATCH, run);
    // Organizing is no reply, no file write and no Git.
    refused(
        &host,
        DISPATCH,
        json!({"type": "thread.stop", "commandId": "c", "threadId": "t-shared"}),
    );
    refused_for(
        &host,
        "projects.writeFile",
        write(&host, "shared", "a.txt"),
        Scope::FilesystemWrite,
    );
    refused_for(
        &host,
        "git.runStackedAction",
        commit(&host, "commit"),
        Scope::SourceControlWrite,
    );
}

#[test]
fn deleting_needs_its_own_level() {
    let mut host = host();
    let delete = json!({"type": "thread.delete", "commandId": "c", "threadId": "t-shared", "onlyIfUnused": false});
    let tidy = ProjectAccess {
        organize: OrganizeAccess::Tidy,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", tidy);
    let error = refusal(&host, DISPATCH, delete.clone());
    assert_eq!(
        error["message"],
        "Deleting chats isn't allowed in this project."
    );
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            organize: OrganizeAccess::TidyAndDelete,
            ..tidy
        },
    );
    forwarded(&host, DISPATCH, delete.clone());
    refused(&host, DISPATCH, command("thread.delete", "t-hidden"));
    // Organizing does not bypass the agent: the approval cap leaves it alone.
    cap_all(&mut host.grant);
    forwarded(&host, DISPATCH, delete);
    host.grant.paused = true;
    refused(&host, DISPATCH, command("thread.settle", "t-shared"));
}

#[test]
fn organized_rows_carry_the_hosts_organisation() {
    let mut host = host();
    let tidy = ProjectAccess {
        organize: OrganizeAccess::Tidy,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", tidy);
    let mut s = session();
    let id = open(&mut s, &host, 1, "orchestration.subscribeShell", json!({}));
    let mut row = fixtures::thread_shell("t-shared", "p-shared", None);
    row["pinnedAt"] = json!("2030-01-01T00:00:00.000Z");
    row["lastVisitedAt"] = json!("x");
    let out = server(
        &mut s,
        &host,
        json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "thread.updated", "sequence": 50, "location": "active", "thread": row}]}),
    );
    let thread = &parse(&out.client)[0]["values"][0]["thread"];
    assert_eq!(thread["pinnedAt"], "2030-01-01T00:00:00.000Z");
    assert!(thread.get("lastVisitedAt").is_none());
}

#[test]
fn files_are_written_only_inside_the_project_and_never_its_hooks_or_scripts() {
    let mut host = host();
    nest(&mut host);
    let tag = "projects.writeFile";
    refused_for(
        &host,
        tag,
        write(&host, "shared", "src/new.rs"),
        Scope::FilesystemWrite,
    );
    let files = ProjectAccess {
        files: true,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", files);
    forwarded(&host, tag, write(&host, "shared", "src/new.rs"));
    forwarded(&host, tag, write(&host, "shared", "deep/new/dir/file.txt"));
    forwarded(&host, tag, write(&host, "shared/src", "lib.rs"));
    forwarded(&host, tag, write(&host, "shared", "sub/t3.json"));
    forwarded(&host, tag, write(&host, "worktrees/feature", "src/main.rs"));

    for (cwd, relative) in [
        ("shared", ".git/hooks/pre-commit"),
        ("shared", ".GIT/config"),
        ("shared", "src/../.git/config"),
        ("shared", ".git./hooks/x"),
        ("shared", "git~1/hooks/x"),
        ("shared/.git", "hooks/pre-commit"),
        ("shared", "t3.json"),
        ("shared", "T3.JSON"),
        ("shared/src", "../t3.json"),
        ("worktrees/feature", "t3.json"),
        ("worktrees/feature", ".git"),
        ("shared", "../other/secret.txt"),
        ("shared", "nested/x.txt"),
        ("other", "secret.txt"),
        ("ro", "x.txt"),
        ("shared", "src//x"),
        ("shared", "./x"),
        ("shared", " x"),
    ] {
        refused(&host, tag, write(&host, cwd, relative));
    }
    refused(
        &host,
        tag,
        json!({"cwd": host.path("shared"), "relativePath": host.path("other/secret.txt"), "contents": "x"}),
    );
    refused(
        &host,
        tag,
        json!({"cwd": host.path("shared"), "relativePath": "a", "contents": 1}),
    );
    refused(
        &host,
        tag,
        json!({"cwd": host.path("shared"), "relativePath": "a", "contents": "x", "encoding": "b"}),
    );
    // A repository's git dir under another name (a bare clone in the project).
    for dir in ["shared/mirror.git/objects", "shared/mirror.git/refs"] {
        fs::create_dir_all(host.root.join(dir)).unwrap();
    }
    fs::write(host.root.join("shared/mirror.git/HEAD"), "ref: x").unwrap();
    refused(
        &host,
        tag,
        write(&host, "shared", "mirror.git/hooks/post-update"),
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(host.root.join("other"), host.root.join("shared/escape")).unwrap();
        symlink(
            host.root.join("shared/.git"),
            host.root.join("shared/dotgit"),
        )
        .unwrap();
        refused(&host, tag, write(&host, "shared", "escape/secret.txt"));
        refused(&host, tag, write(&host, "shared", "escape/new.txt"));
        refused(
            &host,
            tag,
            write(&host, "shared", "dotgit/hooks/pre-commit"),
        );
    }

    // Files is not Git.
    refused_for(
        &host,
        "git.runStackedAction",
        commit(&host, "commit"),
        Scope::SourceControlWrite,
    );
}

#[test]
fn git_local_commits_and_branches_but_never_pushes() {
    let mut host = host();
    refused_for(
        &host,
        "git.runStackedAction",
        commit(&host, "commit"),
        Scope::SourceControlWrite,
    );
    let local = ProjectAccess {
        preset: Preset::Reply,
        git: GitAccess::Local,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", local);
    let shared = host.path("shared");
    forwarded(&host, "git.runStackedAction", commit(&host, "commit"));
    let mut selected = commit(&host, "commit");
    selected["filePaths"] = json!(["src/lib.rs", "new.txt"]);
    selected["threadId"] = json!("t-shared");
    selected["projectId"] = json!("p-shared");
    selected["featureBranch"] = json!(true);
    forwarded(&host, "git.runStackedAction", selected.clone());
    forwarded(
        &host,
        "vcs.createRef",
        json!({"cwd": shared, "refName": "feature", "switchRef": true}),
    );
    forwarded(
        &host,
        "vcs.switchRef",
        json!({"cwd": shared, "refName": "main"}),
    );
    forwarded(&host, "vcs.init", json!({"cwd": shared, "kind": "git"}));
    forwarded(
        &host,
        "worktreeSetup.cancel",
        json!({"threadId": "t-shared"}),
    );
    forwarded(
        &host,
        "vcs.removeWorktree",
        json!({"cwd": shared, "path": host.path("worktrees/feature")}),
    );

    for action in ["push", "create_pr", "commit_push", "commit_push_pr"] {
        let error = refusal(&host, "git.runStackedAction", commit(&host, action));
        assert_eq!(error["requiredPermission"], "source-control:write");
        assert_eq!(
            error["message"],
            "Git that reaches your remotes (push, pull, new worktrees, pull requests) isn't allowed in this project."
        );
    }
    refused(&host, "vcs.pull", json!({"cwd": shared}));
    refused(
        &host,
        "git.preparePullRequestThread",
        json!({"cwd": shared, "reference": "12", "mode": "local"}),
    );
    // A new worktree fetches and clones submodules: it reaches remotes.
    refused_for(
        &host,
        "vcs.createWorktree",
        json!({"cwd": shared, "refName": "main", "newRefName": "f", "path": null}),
        Scope::SourceControlWrite,
    );
    refused(&host, "git.runStackedAction", commit(&host, "merge"));

    // Everything a request names is the project's own.
    for (key, value) in [
        ("filePaths", json!(["../other/secret.txt"])),
        ("filePaths", json!([host.path("other/secret.txt")])),
        ("filePaths", json!([])),
        ("filePaths", json!(["src//x"])),
        ("projectId", json!("p-other")),
        ("projectId", json!("p-nested")),
        ("threadId", json!("t-hidden")),
        ("threadId", json!("t-ro")),
        ("cwd", json!(host.path("shared/src"))),
        ("cwd", json!(host.path("other"))),
        ("cwd", json!(host.path("ro"))),
        ("unknownField", json!(1)),
        ("featureBranch", json!("yes")),
    ] {
        let mut bad = selected.clone();
        bad[key] = value;
        refused(&host, "git.runStackedAction", bad);
    }
    for bad in [
        "--upload-pack=x",
        ":/fix",
        "a..b",
        "HEAD@{1}",
        "a b",
        "x.lock",
        "a\\b",
    ] {
        refused(
            &host,
            "vcs.createRef",
            json!({"cwd": shared, "refName": bad}),
        );
        refused(
            &host,
            "vcs.switchRef",
            json!({"cwd": shared, "refName": bad}),
        );
        refused(
            &host,
            DISPATCH,
            json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared", "branch": bad}),
        );
    }
    refused(
        &host,
        "vcs.switchRef",
        json!({"cwd": host.path("shared/src"), "refName": "main"}),
    );
    refused(&host, "vcs.init", json!({"cwd": host.path("shared/src")}));
    refused(
        &host,
        "vcs.init",
        json!({"cwd": host.path("worktrees/feature")}),
    );
    refused(&host, "worktreeSetup.cancel", json!({"threadId": "t-ro"}));
    refused(
        &host,
        "worktreeSetup.cancel",
        json!({"threadId": "t-hidden"}),
    );
    // Never a workspace root, never forced.
    refused(
        &host,
        "vcs.removeWorktree",
        json!({"cwd": shared, "path": shared}),
    );
    refused(
        &host,
        "vcs.removeWorktree",
        json!({"cwd": shared, "path": host.path("ro")}),
    );
    refused(
        &host,
        "vcs.removeWorktree",
        json!({"cwd": shared, "path": host.path("worktrees/feature"), "force": true}),
    );
}

#[test]
fn git_needs_a_repository_that_is_the_projects_alone() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    grant(&mut host, "p-ro", full());
    // No repository at the project's root.
    let ro = host.path("ro");
    refused(
        &host,
        "vcs.switchRef",
        json!({"cwd": ro, "refName": "main"}),
    );
    forwarded(&host, "vcs.init", json!({"cwd": ro}));
    // A project nested in this one, shared or not: the repository is not one project's.
    nest(&mut host);
    let shared = host.path("shared");
    refused(
        &host,
        "vcs.switchRef",
        json!({"cwd": shared, "refName": "main"}),
    );
    host.grant.projects.insert(
        ProjectId::new("p-nested"),
        crate::grant::test_support::with_access(full(), crate::grant::ChatScope::All),
    );
    refused(
        &host,
        "vcs.switchRef",
        json!({"cwd": shared, "refName": "main"}),
    );
    refused(&host, "git.runStackedAction", commit(&host, "commit"));
}

#[test]
fn a_pull_request_is_linked_only_to_a_chat_the_friend_may_write_to() {
    let mut host = host();
    let read_only = ProjectAccess {
        preset: Preset::ReadOnly,
        ..full()
    };
    grant(&mut host, "p-shared", read_only);
    let on_chat = |host: &Host, action, thread| {
        let mut payload = commit(host, action);
        payload["threadId"] = json!(thread);
        payload
    };
    // From a read-only chat the pull request is opened for the project, not linked to the chat.
    for action in ["create_pr", "commit_push_pr"] {
        let up = forwarded(
            &host,
            "git.runStackedAction",
            on_chat(&host, action, "t-shared"),
        );
        assert_eq!(up["payload"].get("threadId"), None, "{action}");
        assert_eq!(up["payload"]["projectId"], "p-shared", "{action}");
        for thread in ["t-hidden", "t-ro"] {
            refused(
                &host,
                "git.runStackedAction",
                on_chat(&host, action, thread),
            );
        }
    }
    let up = forwarded(
        &host,
        "git.runStackedAction",
        on_chat(&host, "commit_push", "t-shared"),
    );
    assert_eq!(up["payload"]["threadId"], "t-shared");
    grant(&mut host, "p-shared", full());
    let up = forwarded(
        &host,
        "git.runStackedAction",
        on_chat(&host, "create_pr", "t-shared"),
    );
    assert_eq!(up["payload"]["threadId"], "t-shared");
    assert_eq!(up["payload"].get("projectId"), None);
}

#[test]
fn a_pull_request_is_checked_out_locally_from_a_read_only_chat() {
    let mut host = host();
    let read_only = ProjectAccess {
        preset: Preset::ReadOnly,
        ..full()
    };
    grant(&mut host, "p-shared", read_only);
    let prepare = |thread| json!({"cwd": host.path("shared"), "reference": "#12", "mode": "local", "threadId": thread});
    forwarded(&host, "git.preparePullRequestThread", prepare("t-shared"));
    for thread in ["t-hidden", "t-ro"] {
        refused(&host, "git.preparePullRequestThread", prepare(thread));
    }
}

#[test]
fn git_push_pushes_pulls_and_prepares_pull_requests_of_this_repository() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    let shared = host.path("shared");
    for action in [
        "commit",
        "push",
        "create_pr",
        "commit_push",
        "commit_push_pr",
    ] {
        forwarded(&host, "git.runStackedAction", commit(&host, action));
    }
    forwarded(&host, "vcs.pull", json!({"cwd": shared}));
    let prepare =
        json!({"cwd": shared, "reference": "#12", "mode": "local", "threadId": "t-shared"});
    forwarded(&host, "git.preparePullRequestThread", prepare.clone());
    forwarded(
        &host,
        "vcs.createWorktree",
        json!({"cwd": shared, "refName": "main", "newRefName": "f", "baseRefName": "origin/main", "path": null}),
    );
    for (key, value) in [
        ("reference", json!("https://github.com/someone/else/pull/1")),
        ("reference", json!("12abc")),
        ("mode", json!("remote")),
        // T3 would adopt whichever worktree has the branch checked out.
        ("mode", json!("worktree")),
        ("threadId", json!("t-hidden")),
        ("threadId", json!("t-ro")),
    ] {
        let mut bad = prepare.clone();
        bad[key] = value;
        refused(&host, "git.preparePullRequestThread", bad);
    }
    refused(&host, "vcs.pull", json!({"cwd": shared, "remote": "evil"}));
}

#[test]
fn a_pull_request_is_looked_up_then_checked_out_locally() {
    // T3's dialog offers Local only once the lookup answered.
    let mut host = host();
    let lookup = json!({"cwd": host.path("shared"), "reference": "#12"});
    let prepare = json!({"cwd": host.path("shared"), "reference": "#12", "mode": "local"});
    let local = ProjectAccess {
        git: GitAccess::Local,
        ..full()
    };
    grant(&mut host, "p-shared", local);
    refused(&host, "git.resolvePullRequest", lookup.clone());
    refused(&host, "git.preparePullRequestThread", prepare.clone());

    grant(&mut host, "p-shared", full());
    let up = forwarded(&host, "git.resolvePullRequest", lookup.clone());
    assert_eq!(up["payload"], lookup);
    forwarded(&host, "git.preparePullRequestThread", prepare);
    for (key, value) in [
        ("reference", json!("https://github.com/someone/else/pull/1")),
        ("reference", json!("12abc")),
        ("reference", json!("")),
        ("cwd", json!(host.path("shared/src"))),
        ("cwd", json!(host.path("other"))),
        ("cwd", json!(host.path("ro"))),
        ("mode", json!("local")),
        ("threadId", json!("t-shared")),
    ] {
        let mut bad = lookup.clone();
        bad[key] = value;
        refused(&host, "git.resolvePullRequest", bad);
    }
}

/// Azure DevOps looks a number up across the organization: other repositories' pull requests.
/// T3 looks it up on `origin`'s forge, whichever remote names the project.
#[test]
fn pull_requests_are_looked_up_by_number_only_on_repository_scoped_forges() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    let lookup = json!({"cwd": host.path("shared"), "reference": "#12"});
    let prepare = json!({"cwd": host.path("shared"), "reference": "#12", "mode": "local"});
    for forge in [json!("azure-devops"), json!("unknown"), Value::Null] {
        let mut project = fixtures::project_shell("p-shared", &host.path("shared"));
        project["repositoryIdentity"]["provider"] = forge.clone();
        host.world
            .apply_shell_item(
                &json!({"kind": "project.updated", "sequence": 50, "project": project}),
            )
            .unwrap();
        refused(&host, "git.resolvePullRequest", lookup.clone());
        refused(&host, "git.preparePullRequestThread", prepare.clone());
    }
    // A GitHub `upstream` names the project, but T3 looks numbers up on the Azure `origin`.
    let mut project = fixtures::project_shell("p-shared", &host.path("shared"));
    project["repositoryIdentity"]["locator"]["remoteName"] = json!("upstream");
    project["repositoryIdentity"]["origin"] = json!({
        "canonicalKey": "dev.azure.com/org/proj/_git/app",
        "remoteUrl": "https://dev.azure.com/org/proj/_git/app"});
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 50, "project": project}))
        .unwrap();
    refused(&host, "git.resolvePullRequest", lookup.clone());
    refused(&host, "git.preparePullRequestThread", prepare.clone());
    let project = fixtures::project_shell("p-shared", &host.path("shared"));
    host.world
        .apply_shell_item(&json!({"kind": "project.updated", "sequence": 51, "project": project}))
        .unwrap();
    forwarded(&host, "git.resolvePullRequest", lookup);
    forwarded(&host, "git.preparePullRequestThread", prepare);
}

#[test]
fn worktrees_the_friend_creates_can_become_their_chats() {
    let mut host = host();
    let remotes = ProjectAccess {
        preset: Preset::Reply,
        git: GitAccess::LocalAndPush,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", remotes);
    let shared = host.path("shared");
    let create = json!({"cwd": shared, "refName": "main", "newRefName": "feature", "path": null});
    let mut s = session();
    refused(
        &host,
        "vcs.createWorktree",
        json!({"cwd": shared, "refName": "main", "path": host.path("other/wt")}),
    );
    refused(
        &host,
        "vcs.createWorktree",
        json!({"cwd": shared, "refName": "main"}),
    );
    let id = open(&mut s, &host, 1, "vcs.createWorktree", create);
    fs::create_dir_all(host.root.join("t3-worktrees/repo/feature")).unwrap();
    let made = host.path("t3-worktrees/repo/feature");
    let out = server(
        &mut s,
        &host,
        exit_success(
            &id,
            json!({"worktree": {"path": made, "refName": "feature"}}),
        ),
    );
    assert!(parse(&out.client)[0]["exit"]["_tag"] == "Success");

    let mov = |path: &str| {
        json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared",
            "branch": "feature", "worktreePath": path, "expectedWorktreePath": null})
    };
    let moved = s.on_client_frame(&host.policy(), &request(2, DISPATCH, mov(&made)));
    assert_eq!(parse(&moved.upstream).len(), 1, "{:?}", moved.client);
    // Another socket did not create it; nor is anything else the project's.
    refused(&host, DISPATCH, mov(&made));
    let elsewhere = s.on_client_frame(
        &host.policy(),
        &request(3, DISPATCH, mov(&host.path("other"))),
    );
    assert!(denied(&parse(&elsewhere.client)[0]));
    forwarded(&host, DISPATCH, mov(&host.path("worktrees/feature")));
    forwarded(
        &host,
        DISPATCH,
        json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared", "worktreePath": null, "branch": null}),
    );
    // An agent's message riding on the move is refused.
    let mut continuation = mov(&host.path("worktrees/feature"));
    continuation["continuation"] = json!({"messageId": "m", "text": "go"});
    refused(&host, DISPATCH, continuation);

    // Without Git, a chat's branch and worktree stay where they are.
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            preset: Preset::Reply,
            ..ProjectAccess::default()
        },
    );
    refused_for(
        &host,
        DISPATCH,
        mov(&host.path("worktrees/feature")),
        Scope::SourceControlWrite,
    );
    forwarded(
        &host,
        DISPATCH,
        json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared", "title": "x"}),
    );
}

#[test]
fn a_read_only_chats_branch_and_worktree_stay_where_they_are() {
    // All chats read-only, and a session giving one chat everything (the project Git with it).
    let mut host = host();
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            preset: Preset::ReadOnly,
            ..ProjectAccess::default()
        },
    );
    let session = grant_with([("p-shared", with_access(full(), selected(["t-shared"])))]);
    host.grant = std::mem::take(&mut host.grant).join(session);
    let mov = |thread: &str| {
        json!({"type": "thread.metadata.update", "commandId": "c", "threadId": thread,
            "branch": "feature", "worktreePath": host.path("worktrees/feature")})
    };
    refused_for(&host, DISPATCH, mov("t-wt"), Scope::OrchestrationOperate);
    refused_for(
        &host,
        DISPATCH,
        json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-wt", "worktreePath": null}),
        Scope::OrchestrationOperate,
    );
    forwarded(&host, DISPATCH, mov("t-shared"));
    // Cancelling setup fails the chat's run and deletes its new worktree and branch.
    let cancel = |thread: &str| json!({"threadId": thread});
    refused_for(
        &host,
        "worktreeSetup.cancel",
        cancel("t-wt"),
        Scope::OrchestrationOperate,
    );
    forwarded(&host, "worktreeSetup.cancel", cancel("t-shared"));
}

#[test]
fn the_approval_cap_holds_everything_that_bypasses_the_agent() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    cap_all(&mut host.grant);
    let shared = host.path("shared");
    let error = refusal(&host, "projects.writeFile", write(&host, "shared", "a.txt"));
    assert_eq!(error["requiredPermission"], "filesystem:write");
    assert_eq!(
        error["message"],
        "Editing files is off while the host requires approval for your agent runs."
    );
    for (tag, payload) in [
        ("git.runStackedAction", commit(&host, "commit")),
        ("git.runStackedAction", commit(&host, "push")),
        ("vcs.createRef", json!({"cwd": shared, "refName": "x"})),
        (
            "vcs.createWorktree",
            json!({"cwd": shared, "refName": "main", "path": null}),
        ),
        ("vcs.pull", json!({"cwd": shared})),
        ("vcs.init", json!({"cwd": shared})),
        ("worktreeSetup.cancel", json!({"threadId": "t-shared"})),
        (
            DISPATCH,
            json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared", "branch": "x"}),
        ),
    ] {
        refused_for(&host, tag, payload, Scope::SourceControlWrite);
    }
    let scopes = effective_scopes(&host.grant);
    assert!(!scopes.contains(&Scope::FilesystemWrite));
    assert!(!scopes.contains(&Scope::SourceControlWrite));
    forwarded(&host, DISPATCH, command("thread.settle", "t-shared"));
}

#[test]
fn revoking_git_ends_a_running_action() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        7,
        "git.runStackedAction",
        commit(&host, "commit_push"),
    );
    let progress = json!({"_tag": "Chunk", "requestId": id, "values": [{"kind": "phase_started", "phase": "commit"}]});
    assert_eq!(server(&mut s, &host, progress.clone()).client.len(), 1);

    edit_access(&mut host.grant, "p-shared", |a| a.git = GitAccess::Local);
    let out = server(&mut s, &host, progress);
    assert_eq!(out.close, Some(Close::RESYNC));
    assert!(denied(&parse(&out.client)[0]));
    assert_eq!(
        parse(&out.upstream),
        vec![json!({"_tag": "Interrupt", "requestId": id})]
    );
}

#[test]
fn nothing_works_while_paused() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    host.grant.paused = true;
    let shared = host.path("shared");
    refused(&host, "projects.writeFile", write(&host, "shared", "a.txt"));
    refused(&host, "git.runStackedAction", commit(&host, "commit"));
    refused(
        &host,
        "vcs.switchRef",
        json!({"cwd": shared, "refName": "main"}),
    );
    refused(&host, DISPATCH, command("thread.settle", "t-shared"));
    refused(&host, DISPATCH, command("thread.delete", "t-shared"));
}

/// A friend granted everything still reaches none of these.
#[test]
fn never_grantable_rpcs_stay_refused_for_a_full_collaborator() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    host.grant.terminal = TerminalAccess::Control;
    share_dev_servers(&mut host.grant);
    let shared = host.path("shared");
    for tag in super::super::table::NEVER {
        refused(
            &host,
            tag,
            json!({"threadId": "t-shared", "cwd": shared, "projectId": "p-shared"}),
        );
    }
    for kind in [
        "thread.guest-share.close",
        "thread.guest-message.dismiss",
        "thread.pull-request.link",
        "thread.pull-request-link.sync",
        "thread.pull-request.sync",
        "thread.issue.link",
        "thread.issue.unlink",
        "thread.pull-request.unlink",
        "thread.pull-request.watch",
        "thread.pull-request-watch.sync",
        "thread.pull-request-watch.checks-reopen",
        "thread.project.adopt-folder",
        "thread.title.regeneration.complete",
        "prepared-run.fail",
        "delegated_task.request",
        "thread.created.record",
    ] {
        refused(&host, DISPATCH, command(kind, "t-shared"));
    }
    let scopes = effective_scopes(&host.grant);
    for scope in [
        Scope::SettingsWrite,
        Scope::ProvidersManage,
        Scope::EnvironmentMaintain,
        Scope::DiagnosticsRead,
        Scope::AccessRead,
        Scope::AccessWrite,
        Scope::RelayRead,
        Scope::RelayWrite,
        Scope::PreviewOperate,
    ] {
        assert!(!scopes.contains(&scope), "{scope:?}");
    }
}

/// Review PoC: `git.preparePullRequestThread` in worktree mode answers with an existing
/// worktree when the pull request's branch is checked out there (T3's `reuseExistingWorktree`),
/// a hidden chat's too. It must never become a worktree this friend may move a chat into.
#[test]
fn a_pull_request_never_adopts_a_hidden_chats_worktree() {
    let mut host = host();
    fs::create_dir_all(host.root.join("t3wt/repo/feature-x")).unwrap();
    fs::write(host.root.join("t3wt/repo/feature-x/.git"), "gitdir: x").unwrap();
    fs::write(host.root.join("t3wt/repo/feature-x/secret.env"), "KEY=1").unwrap();
    let hidden_wt = host.path("t3wt/repo/feature-x");
    let mut hidden = fixtures::thread_shell("t-private", "p-shared", None);
    hidden["worktreePath"] = json!(hidden_wt);
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 41, "location": "active", "thread": hidden}))
        .unwrap();
    grant(&mut host, "p-shared", full());
    crate::grant::test_support::show(
        &mut host.grant,
        "p-shared",
        crate::grant::test_support::selected(["t-shared"]),
    );
    let shared = host.path("shared");
    refused(
        &host,
        "projects.readFile",
        json!({"cwd": hidden_wt, "relativePath": "secret.env"}),
    );

    // Worktree mode is refused before it reaches T3.
    refused_for(
        &host,
        "git.preparePullRequestThread",
        json!({"cwd": shared, "reference": "7", "mode": "worktree"}),
        Scope::SourceControlWrite,
    );

    // A worktree creation T3 answers with an existing checkout is not recorded either.
    let mut s = session();
    let create = json!({"cwd": shared, "refName": "feature-x", "path": null});
    let id = open(&mut s, &host, 1, "vcs.createWorktree", create);
    let out = server(
        &mut s,
        &host,
        exit_success(
            &id,
            json!({"worktree": {"path": hidden_wt, "refName": "feature-x"}}),
        ),
    );
    assert_eq!(parse(&out.client)[0]["exit"]["_tag"], "Success");
    let mov = json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared",
        "worktreePath": hidden_wt, "branch": "feature-x"});
    let moved = s.on_client_frame(&host.policy(), &request(2, DISPATCH, mov));
    assert!(
        parse(&moved.upstream).is_empty(),
        "moved into a hidden worktree"
    );
    assert!(denied(&parse(&moved.client)[0]));
    // Nor a project's root, nor a folder holding one.
    for taken in [host.path("ro"), host.root.to_str().unwrap().to_owned()] {
        let mut s = session();
        let create = json!({"cwd": shared, "refName": "main", "path": null});
        let id = open(&mut s, &host, 1, "vcs.createWorktree", create);
        server(
            &mut s,
            &host,
            exit_success(&id, json!({"worktree": {"path": taken, "refName": "main"}})),
        );
        let mov = json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t-shared",
            "worktreePath": taken});
        let moved = s.on_client_frame(&host.policy(), &request(2, DISPATCH, mov));
        assert!(parse(&moved.upstream).is_empty(), "{taken}");
    }
}

/// Review PoC: APFS folds U+017F `ſ` to `s`, so `t3.jſon` creates the file T3 reads as `t3.json`.
#[test]
fn protected_names_are_matched_as_filesystems_fold_them() {
    let mut host = host();
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            files: true,
            ..ProjectAccess::default()
        },
    );
    let tag = "projects.writeFile";
    for relative in [
        "t3.j\u{17f}on",
        "T3.J\u{17f}ON",
        "t3.jso\u{200c}n",
        "t3.json:stream",
        "T3~1.JSO",
        ".g\u{131}t/hooks/pre-commit",
        ".gi\u{200d}t/config",
        "GIT~2/config",
    ] {
        refused_for(
            &host,
            tag,
            write(&host, "shared", relative),
            Scope::FilesystemWrite,
        );
    }
    forwarded(&host, tag, write(&host, "shared", "t3.jsonc"));
    forwarded(&host, tag, write(&host, "shared", "notes~1.txt"));
}

/// A friend builds a bare repository by writing its pieces one by one; Git
/// would discover it and run what its `config` names. Whichever piece comes last is refused.
#[test]
fn a_git_dir_cannot_be_assembled_file_by_file() {
    let mut host = host();
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            files: true,
            ..ProjectAccess::default()
        },
    );
    let tag = "projects.writeFile";
    forwarded(&host, tag, write(&host, "shared", "fake/config"));
    forwarded(&host, tag, write(&host, "shared", "fake/HEAD"));
    fs::create_dir_all(host.root.join("shared/fake")).unwrap();
    fs::write(host.root.join("shared/fake/HEAD"), "ref: refs/heads/main").unwrap();
    forwarded(&host, tag, write(&host, "shared", "fake/objects/info/x"));
    fs::create_dir_all(host.root.join("shared/fake/objects")).unwrap();
    refused(&host, tag, write(&host, "shared", "fake/refs/heads/main"));
    refused(&host, tag, write(&host, "shared", "fake/Refs/x"));
    // The other order: objects and refs first, HEAD last.
    fs::create_dir_all(host.root.join("shared/other/objects")).unwrap();
    fs::create_dir_all(host.root.join("shared/other/refs")).unwrap();
    refused(&host, tag, write(&host, "shared", "other/HEAD"));
    refused(&host, tag, write(&host, "shared", "other/head"));
}

/// Hooks of a repository's configured `core.hooksPath` run on the friend's
/// next commit or checkout.
#[test]
fn files_never_land_in_the_configured_hooks_folder() {
    let mut host = host();
    fs::remove_dir_all(host.root.join("shared/.git")).unwrap();
    let shared = host.root.join("shared");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&shared)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    git(&["config", "core.hooksPath", ".husky/_"]);
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            files: true,
            ..ProjectAccess::default()
        },
    );
    let tag = "projects.writeFile";
    for hook in [
        ".husky/_/pre-commit",
        ".husky/pre-commit",
        ".HU\u{17f}KY/pre-push",
    ] {
        let error = refusal(&host, tag, write(&host, "shared", hook));
        assert_eq!(
            error["message"],
            "Friends can't write the repository's hooks: they run code on the host."
        );
    }
    forwarded(&host, tag, write(&host, "shared", "src/main.rs"));
    git(&["config", "core.hooksPath", "tools/git-hooks"]);
    refused(
        &host,
        tag,
        write(&host, "shared", "tools/git-hooks/post-checkout"),
    );
    forwarded(&host, tag, write(&host, "shared", ".husky/pre-commit"));
}

/// A chat in a new worktree fetches its base, clones submodules and runs the
/// host's setup script and checkout hooks. It needs Git that reaches remotes, never under the
/// approval cap; plain new chats start in the project's own folder or an existing worktree.
#[test]
fn new_worktree_chats_need_git_that_reaches_remotes() {
    let mut host = host();
    let launch = |strategy: Value| {
        json!({"projectId": "p-shared", "threadId": "t-new", "title": "x", "createdBy": "user",
            "creationSource": "web", "runtimeMode": "full-access", "modelSelection": {},
            "workspaceStrategy": strategy,
            "initialMessage": {"messageId": "m", "text": "hi", "attachments": []}})
    };
    let worktree = json!({"type": "worktree", "baseRef": "origin/main", "branch": "t3/x", "startFromOrigin": true});
    let dispatch = |strategy: Value| {
        json!({"type": "message.dispatch", "commandId": "c", "createdBy": "user", "creationSource": "web",
            "threadId": "t-shared", "messageId": "m", "text": "hi", "attachments": [],
            "dispatchMode": {"type": "defer_start", "workspaceStrategy": strategy}})
    };
    // Reply + new chats, no Git: the project's folder and its worktrees only.
    forwarded(
        &host,
        "orchestration.launchThread",
        launch(json!({"type": "root", "branch": "main"})),
    );
    forwarded(
        &host,
        "orchestration.launchThread",
        launch(
            json!({"type": "existing_worktree", "worktreePath": host.path("worktrees/feature")}),
        ),
    );
    refused_for(
        &host,
        "orchestration.launchThread",
        launch(worktree.clone()),
        Scope::SourceControlWrite,
    );
    refused_for(
        &host,
        DISPATCH,
        dispatch(worktree.clone()),
        Scope::SourceControlWrite,
    );
    let local = ProjectAccess {
        preset: Preset::ReplyAndNewChats,
        git: GitAccess::Local,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-shared", local);
    refused_for(
        &host,
        "orchestration.launchThread",
        launch(worktree.clone()),
        Scope::SourceControlWrite,
    );

    grant(&mut host, "p-shared", full());
    forwarded(
        &host,
        "orchestration.launchThread",
        launch(worktree.clone()),
    );
    forwarded(&host, DISPATCH, dispatch(worktree.clone()));
    for (key, bad) in [
        ("baseRef", json!(":/fix the bug")),
        ("baseRef", json!("-")),
        ("baseRef", json!("main@{1}")),
        ("branch", json!("a..b")),
        ("startFromOrigin", json!("yes")),
        ("extra", json!(1)),
    ] {
        let mut strategy = worktree.clone();
        strategy[key] = bad;
        refused(&host, "orchestration.launchThread", launch(strategy));
    }
    refused(
        &host,
        "orchestration.launchThread",
        launch(json!({"type": "root", "branch": "-x"})),
    );

    // The approval cap holds it off, with the rest of Git.
    cap_all(&mut host.grant);
    refused_for(
        &host,
        "orchestration.launchThread",
        launch(worktree),
        Scope::SourceControlWrite,
    );
    forwarded(
        &host,
        "orchestration.launchThread",
        launch(json!({"type": "root"})),
    );
}

/// T3 Code deletes a chat "and its worktree": `thread.delete`, then `vcs.removeWorktree` with
/// `force`, once the worktree is no chat's any more.
#[test]
fn deleting_a_chat_removes_the_worktree_only_it_used() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    let shared = host.path("shared");
    let worktree = host.path("worktrees/feature");
    let remove = json!({"cwd": shared, "path": worktree, "force": true});
    let delete =
        |thread: &str| json!({"type": "thread.delete", "commandId": "c", "threadId": thread});
    let gone = |host: &mut Host, thread: &str, sequence: u64| {
        host.world
            .apply_shell_item(&json!({"kind": "thread.removed", "sequence": sequence, "location": "active", "threadId": thread}))
            .unwrap();
    };
    // Deletes `thread` on `s`, as T3 answers `exit`.
    let deleted = |s: &mut Session, host: &Host, thread: &str, exit: Value| {
        let id = open(s, host, 1, DISPATCH, delete(thread));
        let mut exit = exit;
        exit["requestId"] = id;
        server(s, host, exit);
    };
    let ok = json!({"_tag": "Exit", "exit": {"_tag": "Success", "value": {"sequence": 60}}});
    let next_id = std::cell::Cell::new(10);
    let removed = |s: &mut Session, host: &Host, payload: &Value| {
        next_id.set(next_id.get() + 1);
        let frame = request(next_id.get(), "vcs.removeWorktree", payload.clone());
        parse(&s.on_client_frame(&host.policy(), &frame).upstream).len() == 1
    };

    refused(&host, "vcs.removeWorktree", remove.clone());
    let mut s = session();
    deleted(&mut s, &host, "t-wt", ok.clone());
    // Before the mirror has caught up, and after.
    assert!(removed(&mut s, &host, &remove));
    gone(&mut host, "t-wt", 61);
    assert!(removed(&mut s, &host, &remove));
    // Only on this socket, only with force or without, never another path.
    refused(&host, "vcs.removeWorktree", remove.clone());
    let mut plain = remove.clone();
    plain["force"] = json!(false);
    assert!(removed(&mut s, &host, &plain));
    for path in [shared.clone(), host.path("other"), host.path("worktrees")] {
        let mut other = remove.clone();
        other["path"] = json!(path);
        assert!(!removed(&mut s, &host, &other), "{path}");
    }
    // Deleting needs its own level, and Git its own: neither, nothing; paused, nothing.
    for access in [
        ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..full()
        },
        ProjectAccess {
            git: GitAccess::Off,
            ..full()
        },
    ] {
        grant(&mut host, "p-shared", access);
        assert!(!removed(&mut s, &host, &remove));
    }
    grant(&mut host, "p-shared", full());
    cap_all(&mut host.grant);
    assert!(
        !removed(&mut s, &host, &remove),
        "Git is held off under the approval cap"
    );
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    let mut s = session();
    deleted(&mut s, &host, "t-wt", ok.clone());
    host.grant.paused = true;
    assert!(!removed(&mut s, &host, &remove));
}

/// Deleting a chat shown through the chat it is nested in may remove its worktree too.
#[test]
fn a_nested_chats_worktree_goes_with_it_by_the_chat_it_is_nested_in() {
    let mut host = host();
    grant(&mut host, "p-shared", full());
    crate::grant::test_support::show(
        &mut host.grant,
        "p-shared",
        crate::grant::test_support::selected(["t-shared"]),
    );
    let mut nested = fixtures::thread_shell("t-wt", "p-shared", Some(("t-shared", "subagent")));
    nested["worktreePath"] = json!(host.path("worktrees/feature"));
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 50, "location": "active", "thread": nested}))
        .unwrap();
    let mut s = session();
    let id = open(&mut s, &host, 1, DISPATCH, command("thread.delete", "t-wt"));
    server(
        &mut s,
        &host,
        json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Success", "value": {"sequence": 60}}}),
    );
    host.world
        .apply_shell_item(&json!({"kind": "thread.removed", "sequence": 61, "location": "active", "threadId": "t-wt"}))
        .unwrap();
    let remove =
        json!({"cwd": host.path("shared"), "path": host.path("worktrees/feature"), "force": true});
    let removed = |host: &Host, s: &mut Session, n| {
        let frame = request(n, "vcs.removeWorktree", remove.clone());
        parse(&s.on_client_frame(&host.policy(), &frame).upstream).len() == 1
    };
    assert!(removed(&host, &mut s, 2));
    // Deleting is no longer the friend's on the chat it was nested in.
    edit_access(&mut host.grant, "p-shared", |a| {
        a.organize = OrganizeAccess::Tidy
    });
    assert!(!removed(&host, &mut s, 3));
}

#[test]
fn a_deleted_chats_worktree_another_chat_uses_stays() {
    let thread_in = |host: &mut Host, id: &str, parent: Option<(&str, &str)>, sequence: u64| {
        let mut row = fixtures::thread_shell(id, "p-shared", parent);
        row["worktreePath"] = json!(host.path("worktrees/feature"));
        host.world
            .apply_shell_item(&json!({"kind": "thread.updated", "sequence": sequence, "location": "active", "thread": row}))
            .unwrap();
    };
    let attempt = |host: &Host, delete: Value, answer: Value| {
        let mut s = session();
        let id = open(&mut s, host, 1, DISPATCH, delete);
        let mut answer = answer;
        answer["requestId"] = id;
        server(&mut s, host, answer);
        let remove = json!({"cwd": host.path("shared"), "path": host.path("worktrees/feature"), "force": true});
        let out = s.on_client_frame(&host.policy(), &request(2, "vcs.removeWorktree", remove));
        parse(&out.upstream).len() == 1
    };
    let delete = json!({"type": "thread.delete", "commandId": "c", "threadId": "t-wt"});
    let ok = json!({"_tag": "Exit", "exit": {"_tag": "Success", "value": {"sequence": 60}}});

    // Its side chats go with it; a subagent or another chat, hidden or not, does not.
    let mut host = host();
    grant(&mut host, "p-shared", full());
    thread_in(&mut host, "t-wt-side", Some(("t-wt", "side")), 50);
    assert!(attempt(&host, delete.clone(), ok.clone()));
    for (id, parent) in [
        ("t-wt-sub", Some(("t-wt", "subagent"))),
        ("t-private", None),
    ] {
        let mut host = self::host();
        grant(&mut host, "p-shared", full());
        crate::grant::test_support::show(
            &mut host.grant,
            "p-shared",
            crate::grant::test_support::selected(["t-wt"]),
        );
        thread_in(&mut host, id, parent, 50);
        assert!(!attempt(&host, delete.clone(), ok.clone()), "{id}");
    }
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    thread_in(&mut host, "t-hidden-wt", None, 50);
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 51, "location": "active",
            "thread": {"id": "t-hidden-wt", "projectId": "p-other", "title": "x", "worktreePath": host.path("worktrees/feature"),
                "lineage": {}}}))
        .unwrap();
    assert!(
        !attempt(&host, delete.clone(), ok.clone()),
        "another project's chat"
    );
    // An archived chat still working there, which the feed learns of apart.
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    let mut archived = fixtures::thread_shell("t-old", "p-shared", None);
    archived["worktreePath"] = json!(host.path("worktrees/feature"));
    host.world
        .apply_archived_snapshot(&json!({"threads": [archived]}))
        .unwrap();
    assert!(
        !attempt(&host, delete.clone(), ok.clone()),
        "an archived chat"
    );

    // A delete T3 refused, or one that may leave the chat, frees nothing.
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    let failed = json!({"_tag": "Exit", "exit": {"_tag": "Failure", "cause": [{"_tag": "Die", "defect": "x"}]}});
    assert!(!attempt(&host, delete.clone(), failed));
    let mut unused = delete.clone();
    unused["onlyIfUnused"] = json!(true);
    assert!(!attempt(&host, unused, ok.clone()));
    // A chat working in its project's own folder has no worktree to remove.
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    let mut row = fixtures::thread_shell("t-root", "p-shared", None);
    row["worktreePath"] = json!(host.path("shared"));
    host.world
        .apply_shell_item(
            &json!({"kind": "thread.updated", "sequence": 52, "location": "active", "thread": row}),
        )
        .unwrap();
    let mut s = session();
    let id = open(
        &mut s,
        &host,
        1,
        DISPATCH,
        json!({"type": "thread.delete", "commandId": "c", "threadId": "t-root"}),
    );
    let mut answer = ok.clone();
    answer["requestId"] = id;
    server(&mut s, &host, answer);
    let root = json!({"cwd": host.path("shared"), "path": host.path("shared"), "force": true});
    let out = s.on_client_frame(&host.policy(), &request(2, "vcs.removeWorktree", root));
    assert!(parse(&out.upstream).is_empty());
}

/// Stopping a session detaches the chat's provider session; it is a stop.
#[test]
fn detaching_a_provider_session_is_a_stop() {
    let mut host = host();
    let detach = |thread: &str| {
        json!({"type": "provider-session.detach", "commandId": "c", "threadId": thread,
            "providerSessionId": "ps", "reason": "client-requested"})
    };
    forwarded(&host, DISPATCH, detach("t-shared"));
    forwarded(&host, DISPATCH, detach("t-sub"));
    refused_for(&host, DISPATCH, detach("t-ro"), Scope::OrchestrationOperate);
    refused(&host, DISPATCH, detach("t-hidden"));
    cap_all(&mut host.grant);
    forwarded(&host, DISPATCH, detach("t-shared"));
    host.grant.paused = true;
    refused(&host, DISPATCH, detach("t-shared"));
}

/// Retrying a failed workspace preparation runs it again: a new worktree's fetches and setup
/// script, then the run. The policy can't see the run's workspace, so it needs what a run in a
/// new worktree needs.
#[test]
fn retrying_a_failed_preparation_needs_what_starting_it_needs() {
    let mut host = host();
    let retry = |thread: &str| json!({"type": "prepared-run.retry", "commandId": "c", "threadId": thread, "runId": "r"});
    refused_for(
        &host,
        DISPATCH,
        retry("t-shared"),
        Scope::SourceControlWrite,
    );
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            git: GitAccess::Local,
            ..full()
        },
    );
    refused_for(
        &host,
        DISPATCH,
        retry("t-shared"),
        Scope::SourceControlWrite,
    );
    grant(
        &mut host,
        "p-shared",
        ProjectAccess {
            preset: Preset::Reply,
            ..full()
        },
    );
    forwarded(&host, DISPATCH, retry("t-shared"));
    forwarded(&host, DISPATCH, retry("t-wt"));
    grant(&mut host, "p-ro", full());
    edit_access(&mut host.grant, "p-ro", |a| a.preset = Preset::ReadOnly);
    refused_for(&host, DISPATCH, retry("t-ro"), Scope::OrchestrationOperate);
    refused(&host, DISPATCH, retry("t-hidden"));
    // The approval cap holds Git that reaches remotes off.
    cap_all(&mut host.grant);
    refused_for(
        &host,
        DISPATCH,
        retry("t-shared"),
        Scope::SourceControlWrite,
    );
    let mut host = self::host();
    grant(&mut host, "p-shared", full());
    host.grant.paused = true;
    refused(&host, DISPATCH, retry("t-shared"));
}

/// The usage-limit banner: "Resume at reset" is a run the friend starts, "Snooze until reset"
/// the host's organisation.
#[test]
fn usage_limit_recovery_follows_reply_and_organize() {
    let mut host = host();
    let recover = |thread: &str, recovery: Value| json!({"type": "thread.metadata.update", "commandId": "c", "threadId": thread, "limitRecovery": recovery});
    let at = "2030-01-01T00:00:00.000Z";
    let resume = |on: bool| json!({"runId": "r", "resetAt": at, "autoResume": on});
    let snooze = |on: bool| json!({"runId": "r", "resetAt": at, "snooze": on});

    forwarded(&host, DISPATCH, recover("t-shared", resume(true)));
    forwarded(&host, DISPATCH, recover("t-shared", resume(false)));
    refused_for(
        &host,
        DISPATCH,
        recover("t-ro", resume(true)),
        Scope::OrchestrationOperate,
    );
    refused(&host, DISPATCH, recover("t-hidden", resume(true)));
    let error = refusal(&host, DISPATCH, recover("t-shared", snooze(true)));
    assert_eq!(
        error["message"],
        "Organizing chats isn't allowed in this project."
    );
    refused(&host, DISPATCH, recover("t-shared", Value::Null));
    for bad in [
        json!({"runId": "r", "resetAt": at}),
        json!({"runId": "r", "resetAt": at, "autoResume": "yes"}),
        json!({"runId": "r", "resetAt": at, "autoResume": true, "continuation": {"text": "x"}}),
        json!("now"),
    ] {
        refused(&host, DISPATCH, recover("t-shared", bad));
    }
    let mut renamed = recover("t-shared", resume(true));
    renamed["linkedPullRequest"] = json!(null);
    refused(&host, DISPATCH, renamed);

    let tidy = ProjectAccess {
        organize: OrganizeAccess::Tidy,
        ..ProjectAccess::default()
    };
    grant(&mut host, "p-ro", tidy);
    forwarded(&host, DISPATCH, recover("t-ro", snooze(true)));
    forwarded(&host, DISPATCH, recover("t-ro", snooze(false)));
    forwarded(&host, DISPATCH, recover("t-ro", Value::Null));
    refused(&host, DISPATCH, recover("t-ro", resume(false)));

    // Under the approval cap a run resumes only on a chat already in approval mode.
    cap_all(&mut host.grant);
    assert_eq!(
        refusal(&host, DISPATCH, recover("t-shared", resume(true)))["message"],
        "The host requires approval mode for agent runs you start."
    );
    forwarded(&host, DISPATCH, recover("t-shared", resume(false)));
    let mut approval = fixtures::thread_shell("t-shared", "p-shared", None);
    approval["runtimeMode"] = json!("approval-required");
    host.world
        .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 70, "location": "active", "thread": approval}))
        .unwrap();
    forwarded(&host, DISPATCH, recover("t-shared", resume(true)));
    host.grant.paused = true;
    refused(&host, DISPATCH, recover("t-shared", resume(false)));
}

/// Git that writes needs a repository that is the project's alone: a project inside
/// a larger repository, whose top now shows in its identity, gets none of it.
#[test]
fn a_project_inside_a_larger_repository_gets_no_git_writes() {
    let mut host = host();
    fs::remove_dir_all(host.root.join("shared/.git")).unwrap();
    host.repository("");
    grant(&mut host, "p-shared", full());
    let shared = host.path("shared");
    let mut selected = commit(&host, "commit");
    selected["filePaths"] = json!(["shared/src/lib.rs"]);
    for (tag, payload) in [
        ("git.runStackedAction", commit(&host, "commit")),
        ("git.runStackedAction", commit(&host, "commit_push")),
        ("git.runStackedAction", selected),
        (
            "vcs.createWorktree",
            json!({"cwd": shared, "refName": "main", "path": null}),
        ),
        ("vcs.createRef", json!({"cwd": shared, "refName": "x"})),
        ("vcs.switchRef", json!({"cwd": shared, "refName": "main"})),
        ("vcs.pull", json!({"cwd": shared})),
        (
            "git.preparePullRequestThread",
            json!({"cwd": shared, "reference": "1", "mode": "local"}),
        ),
        (
            "vcs.removeWorktree",
            json!({"cwd": shared, "path": host.path("worktrees/feature")}),
        ),
    ] {
        let error = refusal(&host, tag, payload);
        assert_eq!(
            error["message"],
            "Git works only at the root of a shared project or chat worktree that is its own repository.",
            "{tag}"
        );
    }
    // Its chats' own worktrees are repositories of their own.
    let worktree = host.path("worktrees/feature");
    forwarded(
        &host,
        "vcs.switchRef",
        json!({"cwd": worktree, "refName": "main"}),
    );
}

/// Git passes over a `.git` that is no git dir (a leftover empty folder) and commits to the
/// larger repository around it, so that project gets no Git writes either.
#[test]
fn an_empty_git_folder_makes_no_repository() {
    let mut host = host();
    fs::remove_dir_all(host.root.join("shared/.git")).unwrap();
    fs::create_dir(host.root.join("shared/.git")).unwrap();
    host.repository("");
    grant(&mut host, "p-shared", full());
    let error = refusal(&host, "git.runStackedAction", commit(&host, "commit"));
    assert_eq!(
        error["message"],
        "Git works only at the root of a shared project or chat worktree that is its own repository."
    );
}

/// Nor does a `.git` whose `HEAD` is broken (a crash can leave it empty): Git searches on.
#[test]
fn a_git_folder_with_a_broken_head_makes_no_repository() {
    let mut host = host();
    fs::write(host.root.join("shared/.git/HEAD"), "").unwrap();
    host.repository("");
    assert_eq!(
        repository_top(&host.root.join("shared")),
        Some(host.root.as_path())
    );
    grant(&mut host, "p-shared", full());
    let error = refusal(&host, "git.runStackedAction", commit(&host, "commit"));
    assert_eq!(
        error["message"],
        "Git works only at the root of a shared project or chat worktree that is its own repository."
    );
}
