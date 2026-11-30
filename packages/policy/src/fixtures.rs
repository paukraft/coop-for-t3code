//! Synthetic host state shared by the unit tests. Nothing here resembles real projects.
//!
//! Projects: `p-shared` (`/w/shared`), `p-ro` (`/w/ro`), `p-other` (`/w/other`, never shared).
//! Threads in `p-shared`: `t-shared` with subagent `t-sub`, `t-other-chat` with side chat
//! `t-side`, archived `t-archived`. In `p-ro`: `t-ro`. In `p-other`: `t-hidden` with subagent
//! `t-hidden-sub`.
//! T3 names `t-shared` for `:5173`, `t-hidden` for `:3000`, no thread for `:8080`.

use crate::grant::test_support::{grant_with, project};
use crate::grant::{ChatScope, Grant, Preset};
use crate::ids::ProjectId;
use crate::policy::Policy;
use crate::tunnel::{DevServer, Socket};
use crate::world::World;
use serde_json::{Value, json};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

/// Links the directory `link` to `target`: a symlink, or on Windows a junction, which anyone may
/// make there.
pub fn link_dir(target: impl AsRef<Path>, link: impl AsRef<Path>) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // `mklink` reads a `/` as a switch.
        let native = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([native(link.as_ref()), native(target.as_ref())])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

pub fn project_shell(id: &str, root: &str) -> Value {
    json!({"id": id, "title": format!("Title of {id}"), "workspaceRoot": root, "scripts": [],
        "repositoryIdentity": {"canonicalKey": format!("github.com/host/{id}"),
            "locator": {"source": "git-remote", "remoteName": "origin", "remoteUrl": format!("git@github.com:host/{id}.git")},
            "provider": "github"},
        "defaultModelSelection": null, "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z"})
}

pub fn thread_shell(id: &str, project: &str, parent: Option<(&str, &str)>) -> Value {
    let (parent_id, relationship, side_chat) = match parent {
        None => (Value::Null, Value::Null, false),
        Some((p, "side")) => (json!(p), json!("fork"), true),
        Some((p, rel)) => (json!(p), json!(rel), false),
    };
    json!({"id": id, "projectId": project, "title": format!("Chat {id}"), "runtimeMode": "full-access",
        "worktreePath": null, "branch": null, "status": "idle",
        "lineage": {"parentThreadId": parent_id, "relationshipToParent": relationship,
            "rootThreadId": id, "sideChat": side_chat},
        "latestVisibleMessage": {"id": "m", "role": "user", "text": format!("secret of {id}"), "updatedAt": "x"}})
}

pub fn world_snapshot() -> Value {
    snapshot_with_roots("/w/shared", "/w/ro", "/w/other")
}

pub fn snapshot_with_roots(shared: &str, ro: &str, other: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "snapshotSequence": 10,
        "projects": [project_shell("p-shared", shared), project_shell("p-ro", ro), project_shell("p-other", other)],
        "threads": [
            thread_shell("t-shared", "p-shared", None),
            thread_shell("t-sub", "p-shared", Some(("t-shared", "subagent"))),
            thread_shell("t-other-chat", "p-shared", None),
            thread_shell("t-side", "p-shared", Some(("t-other-chat", "side"))),
            thread_shell("t-ro", "p-ro", None),
            thread_shell("t-hidden", "p-other", None),
            thread_shell("t-hidden-sub", "p-other", Some(("t-hidden", "subagent"))),
        ],
        "archivedThreads": [thread_shell("t-archived", "p-shared", None)],
    })
}

pub fn snapshot_item(snapshot: Value) -> Value {
    json!({"kind": "snapshot", "snapshot": snapshot})
}

pub fn servers_list() -> Value {
    json!({"scannedAt": "x", "servers": [
        {"host": "127.0.0.1", "port": 5173, "url": "http://127.0.0.1:5173", "processName": "vite", "pid": 10,
            "terminal": {"threadId": "t-shared", "terminalId": "term"}},
        {"host": "127.0.0.1", "port": 3000, "url": "http://127.0.0.1:3000", "processName": "next", "pid": 11,
            "terminal": null, "agent": {"threadId": "t-hidden"}},
        {"host": "127.0.0.1", "port": 8080, "url": "http://127.0.0.1:8080", "processName": null, "pid": null, "terminal": null},
    ]})
}

pub fn world() -> World {
    let mut world = World::default();
    world
        .apply_shell_item(&snapshot_item(world_snapshot()))
        .unwrap();
    world.set_local_servers(&servers_list()).unwrap();
    world
}

fn dev_server(port: u16, project: &str, dir: PathBuf) -> DevServer {
    DevServer {
        port,
        project_id: ProjectId::new(project),
        worktree_of: Vec::new(),
        dirs: vec![dir],
        label: "node".to_owned(),
        sockets: vec![socket(port)],
    }
}

/// A socket on IPv4 loopback held by pid 1.
pub fn socket(port: u16) -> Socket {
    Socket {
        addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        pid: 1,
        started: 1,
    }
}

/// `p-shared` with every chat and new chats, `p-ro` read-only.
pub fn grant() -> Grant {
    grant_with([
        (
            "p-shared",
            project(Preset::ReplyAndNewChats, ChatScope::All),
        ),
        ("p-ro", project(Preset::ReadOnly, ChatScope::All)),
    ])
}

/// The fixture host on real directories, for rules that resolve paths: the projects' roots are
/// `shared` (holding `src/lib.rs`), `ro` and `other` (holding `secret.txt`) in a temporary
/// folder, with the fixture grant. Dev servers the scan found: `:5173` and `:4000` in `shared`,
/// `:3000` in `other`.
pub struct Host {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub world: World,
    pub grant: Grant,
}

impl Host {
    pub fn new() -> Host {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        for d in ["shared/src", "ro", "other"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("shared/src/lib.rs"), "").unwrap();
        fs::write(root.join("other/secret.txt"), "").unwrap();
        let mut world = World::default();
        let p = |d: &str| root.join(d).to_str().unwrap().to_owned();
        world
            .apply_shell_item(&snapshot_item(snapshot_with_roots(
                &p("shared"),
                &p("ro"),
                &p("other"),
            )))
            .unwrap();
        world.set_local_servers(&servers_list()).unwrap();
        world.set_dev_servers(vec![
            dev_server(3000, "p-other", root.join("other")),
            dev_server(4000, "p-shared", root.join("shared")),
            dev_server(5173, "p-shared", root.join("shared")),
        ]);
        Host {
            _dir: dir,
            root,
            world,
            grant: grant(),
        }
    }

    pub fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_str().unwrap().to_owned()
    }

    /// Makes `rel` the top of a repository: a `.git` folder Git takes as a git directory.
    pub fn repository(&self, rel: &str) {
        let git = self.root.join(rel).join(".git");
        for dir in ["objects", "refs"] {
            fs::create_dir_all(git.join(dir)).unwrap();
        }
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    pub fn policy(&self) -> Policy<'_> {
        Policy::new(&self.grant, &self.world)
    }
}
