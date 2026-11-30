//! The shell (sidebar) view: projects and threads, cut down to what a friend may see. Used for
//! the `orchestration.subscribeShell` stream, the archived snapshot and the HTTP snapshot.

use crate::git::public_remote;
use crate::grant::{Cap, ChatAccess, Grant};
use crate::ids::ProjectId;
use crate::policy::Policy;
use crate::world::{Location, ProjectInfo, ThreadInfo};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Snapshot fields a friend's client gets (T3's shell, HTTP shell and archived shell
/// snapshots): rows and cursors, never counts or digests over everything the host has.
const SNAPSHOT_KEYS: [&str; 5] = [
    "schemaVersion",
    "snapshotSequence",
    "projects",
    "threads",
    "archivedThreads",
];

/// `OrchestrationProjectShell` fields a friend's client gets. Left out: the host's own pinning
/// and pulling. The repository identity is cut down (see [`repository_identity`]).
const PROJECT_KEYS: [&str; 13] = [
    "id",
    "title",
    "hasCustomTitle",
    "workspaceRoot",
    "repositoryIdentity",
    "defaultModelSelection",
    "defaultThreadEnvMode",
    "faviconPath",
    "projectIcon",
    "scripts",
    "archivedAt",
    "createdAt",
    "updatedAt",
];

/// `RepositoryIdentity` fields: what commit links and the repository's name need.
const REPOSITORY_KEYS: [&str; 9] = [
    "canonicalKey",
    "locator",
    "webUrl",
    "rootPath",
    "displayName",
    "provider",
    "owner",
    "name",
    "origin",
];
const LOCATOR_KEYS: [&str; 3] = ["source", "remoteName", "remoteUrl"];
const ORIGIN_KEYS: [&str; 3] = ["canonicalKey", "remoteUrl", "displayName"];

/// `OrchestrationV2ThreadShell` fields a friend's client gets: every required one, and the
/// optional ones that show a chat and its run. Left out: pull request and issue links (the
/// host's forge), link, delegation and import origins (other machines and threads), guest
/// messages, visits, and the host's organisation unless the friend may organize the chat's
/// project (see [`ORGANIZE_THREAD_KEYS`]).
const THREAD_KEYS: [&str; 48] = [
    "createdBy",
    "creationSource",
    "id",
    "projectId",
    "title",
    "providerInstanceId",
    "modelSelection",
    "runtimeMode",
    "interactionMode",
    "branch",
    "worktreePath",
    "lineage",
    "forkedFrom",
    "activeProviderThreadId",
    "latestRunId",
    "latestRunRequestedAt",
    "latestRunStartedAt",
    "latestRunCompletedAt",
    "latestRunStopRequested",
    "latestRunBackgroundWake",
    "activeRunId",
    "activityRunStartedAt",
    "activityRunStatus",
    "blockedOnThreadWait",
    "status",
    "lastError",
    "lastErrorClass",
    "lastErrorCode",
    "usageLimitResetAt",
    "pendingRuntimeRequest",
    "latestVisibleMessage",
    "latestUserMessageAt",
    "latestUserAuthoredMessageAt",
    "hasActionableProposedPlan",
    "pendingBackgroundTasks",
    "providerInstanceHistory",
    "goal",
    "limitRecovery",
    "itemCount",
    "visibleItemCount",
    "createdAt",
    "updatedAt",
    "archivedAt",
    "settledOverride",
    "settledAt",
    "unsettledAt",
    "titleRegeneration",
    "deletedAt",
];

/// The organisation a friend who may organize a chat's project sees and changes along with
/// the host (pins, order, snoozes, auto-settle opt-out, tags).
const ORGANIZE_THREAD_KEYS: [&str; 7] = [
    "pinnedAt",
    "pinOrderKey",
    "activeOrderKey",
    "snoozedUntil",
    "snoozedAt",
    "autoSettleDisabledAt",
    "tags",
];

pub(crate) fn keep_keys(object: &mut Map<String, Value>, keys: &[&str]) {
    object.retain(|key, _| keys.contains(&key.as_str()));
}

/// A visible thread's shell row, cut to `THREAD_KEYS`, and `ORGANIZE_THREAD_KEYS` where the
/// friend may organize it (`chat`).
pub(crate) fn sanitize_thread(chat: ChatAccess, thread: &mut Value) {
    let organized = chat.access.stores(Cap::Organize);
    if let Some(thread) = thread.as_object_mut() {
        thread.retain(|key, _| {
            THREAD_KEYS.contains(&key.as_str())
                || organized && ORGANIZE_THREAD_KEYS.contains(&key.as_str())
        });
    }
}

fn sanitize_project(policy: &Policy, project: &mut Value) {
    let Some(project) = project.as_object_mut() else {
        return;
    };
    keep_keys(project, &PROJECT_KEYS);
    let workspace = project.get("workspaceRoot").and_then(Value::as_str);
    let identity = project
        .get("repositoryIdentity")
        .and_then(|identity| repository_identity(policy, workspace, identity));
    match identity {
        Some(identity) => project.insert("repositoryIdentity".into(), identity),
        None => project.remove("repositoryIdentity"),
    };
}

/// A project's repository identity without what it could leak: remotes without credentials
/// ([`public_remote`]), and the repository's root only where it lies inside the share or holds
/// the project's `workspace` as named (a project inside a larger repository: T3 strips the root
/// from diff paths, and the workspace root already shows it). None for a repository whose
/// remote is on the host itself, or whose key is not a remote's `host/path`.
fn repository_identity(
    policy: &Policy,
    workspace: Option<&str>,
    identity: &Value,
) -> Option<Value> {
    let mut identity = identity.as_object()?.clone();
    keep_keys(&mut identity, &REPOSITORY_KEYS);
    let locator = identity.get_mut("locator")?.as_object_mut()?;
    keep_keys(locator, &LOCATOR_KEYS);
    public_url_at(locator, "remoteUrl");
    if !locator.contains_key("remoteUrl") || !remote_key(&identity["canonicalKey"]) {
        return None;
    }
    public_url_at(&mut identity, "webUrl");
    let root = identity.get("rootPath").and_then(Value::as_str);
    let holds_workspace = |root: &str| workspace.is_some_and(|w| Path::new(w).starts_with(root));
    if !root.is_some_and(|root| holds_workspace(root) || policy.sandbox().resolve(root).is_some()) {
        identity.remove("rootPath");
    }
    if let Some(origin) = identity.get_mut("origin").and_then(Value::as_object_mut) {
        keep_keys(origin, &ORIGIN_KEYS);
        public_url_at(origin, "remoteUrl");
    }
    if identity.contains_key("origin") && !remote_key(&identity["origin"]["canonicalKey"]) {
        identity.remove("origin");
    }
    Some(Value::Object(identity))
}

/// The remote at `key`, without credentials, or nothing.
fn public_url_at(object: &mut Map<String, Value>, key: &str) {
    let Some(url) = object.get(key) else {
        return;
    };
    match url.as_str().and_then(public_remote) {
        Some(url) => object.insert(key.into(), json!(url)),
        None => object.remove(key),
    };
}

/// A repository key as T3 derives it from a remote it can parse (`host/path`). For any other
/// remote T3 keys it by the remote itself, which may be a host path or carry credentials.
fn remote_key(key: &Value) -> bool {
    key.as_str().is_some_and(|key| {
        let host_path = key.split_once('/').is_some_and(|(host, path)| {
            !host.is_empty() && !host.starts_with('.') && !path.is_empty()
        });
        let drive = key.as_bytes().get(1) == Some(&b':');
        host_path && !drive && !key.contains("://") && !key.contains(['@', '\\', '~'])
    })
}

/// What one shell stream has shown its client, so removals reach it only for rows it has, and
/// what it withheld.
#[derive(Debug, Default)]
pub(crate) struct ShellView {
    pub(crate) projects: HashSet<String>,
    threads: HashSet<String>,
    /// Threads of shared projects that the last snapshot or update with them withheld, and
    /// their project then. T3 reports each thread it deletes or archives as removed, so this
    /// holds no more than those projects' open chats.
    withheld: HashMap<String, ProjectId>,
}

impl ShellView {
    /// Forgets the withheld threads that `grant` shows now, and returns whether there were any:
    /// T3 does not send their rows again. One now in another project counts only there, even
    /// if the friend started it.
    pub(crate) fn missed(&mut self, grant: &Grant) -> bool {
        let withheld = self.withheld.len();
        self.withheld
            .retain(|thread, project| grant.chat(project.as_str(), &[thread]).is_none());
        self.withheld.len() < withheld
    }
}

/// Filters a shell snapshot in place and returns what it kept and withheld.
pub(crate) fn filter_snapshot(policy: &Policy, snapshot: &mut Value) -> ShellView {
    let Some(obj) = snapshot.as_object_mut() else {
        *snapshot = json!({"projects": [], "threads": [], "archivedThreads": []});
        return Default::default();
    };
    keep_keys(obj, &SNAPSHOT_KEYS);

    let mut projects = HashSet::new();
    if let Some(list) = obj.get_mut("projects").and_then(Value::as_array_mut) {
        list.retain(|p| {
            let shared = ProjectInfo::from_shell(p)
                .filter(|p| policy.grant.project(p.id.as_str()).is_some());
            shared.map(|p| projects.insert(p.id.0)).is_some()
        });
        list.iter_mut()
            .for_each(|project| sanitize_project(policy, project));
    }

    let lists = [
        ("threads", Location::Active),
        ("archivedThreads", Location::Archive),
    ];
    let index: HashMap<String, ThreadInfo> = lists
        .iter()
        .flat_map(|(key, at)| {
            obj.get(*key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |t| (t, *at))
        })
        .filter_map(|(t, at)| ThreadInfo::from_shell(t, at))
        .map(|t| (t.id.0.clone(), t))
        .collect();
    let lookup = |id: &str| index.get(id).or_else(|| policy.world.thread(id));
    let chats: HashMap<&str, ChatAccess> = index
        .values()
        .filter_map(|t| Some((t.id.as_str(), policy.chat(t, lookup)?)))
        .collect();
    for (key, _) in lists {
        if let Some(list) = obj.get_mut(key).and_then(Value::as_array_mut) {
            list.retain_mut(|thread| {
                let chat = thread["id"].as_str().and_then(|id| chats.get(id));
                if let Some(chat) = chat {
                    sanitize_thread(*chat, thread);
                }
                chat.is_some()
            });
        }
    }
    let withheld = index
        .values()
        .filter(|t| !chats.contains_key(t.id.as_str()))
        .filter(|t| policy.grant.project(t.project_id.as_str()).is_some())
        .map(|t| (t.id.0.clone(), t.project_id.clone()))
        .collect();
    ShellView {
        projects,
        threads: chats.into_keys().map(str::to_owned).collect(),
        withheld,
    }
}

/// Filters one shell stream item, rebuilt from the fields of its kind. `None` drops it.
pub(crate) fn filter_item(policy: &Policy, view: &mut ShellView, mut item: Value) -> Option<Value> {
    let keys: &[&str] = match item["kind"].as_str()? {
        "snapshot" => {
            let filtered = filter_snapshot(policy, &mut item["snapshot"]);
            let kept_roots: HashSet<String> = item["snapshot"]["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["workspaceRoot"].as_str().map(str::to_owned))
                .collect();
            match item
                .get_mut("resolvedRepositoryIdentityRoots")
                .and_then(Value::as_array_mut)
            {
                // An enrichment of some projects: the view only grows.
                Some(roots) => {
                    roots.retain(|r| r.as_str().is_some_and(|r| kept_roots.contains(r)));
                    view.projects.extend(filtered.projects);
                    view.threads.extend(filtered.threads);
                }
                None => *view = filtered,
            }
            &["kind", "snapshot", "resolvedRepositoryIdentityRoots"]
        }
        "project.updated" => {
            let project = ProjectInfo::from_shell(&item["project"])?;
            policy.grant.project(project.id.as_str())?;
            view.projects.insert(project.id.0);
            sanitize_project(policy, &mut item["project"]);
            &["kind", "sequence", "project"]
        }
        "project.removed" => {
            if !view.projects.remove(item["projectId"].as_str()?) {
                return None;
            }
            &["kind", "sequence", "projectId"]
        }
        "thread.updated" => {
            let at = match item["location"].as_str()? {
                "active" => Location::Active,
                "archive" => Location::Archive,
                _ => return None,
            };
            let thread = ThreadInfo::from_shell(&item["thread"], at)?;
            if let Some(chat) = policy.chat(&thread, |id| policy.world.thread(id)) {
                view.withheld.remove(thread.id.as_str());
                view.threads.insert(thread.id.0);
                sanitize_thread(chat, &mut item["thread"]);
                &["kind", "sequence", "location", "thread"]
            } else {
                // Moved out of what the friend sees (another project, say): gone for them.
                let removed = view.threads.remove(thread.id.as_str()).then(|| {
                    json!({"kind": "thread.removed", "sequence": item["sequence"], "location": item["location"], "threadId": thread.id.0})
                });
                if policy.grant.project(thread.project_id.as_str()).is_some() {
                    view.withheld.insert(thread.id.0, thread.project_id);
                } else {
                    view.withheld.remove(thread.id.as_str());
                }
                return removed;
            }
        }
        "thread.removed" => {
            let thread = item["threadId"].as_str()?;
            view.withheld.remove(thread);
            if !view.threads.remove(thread) {
                return None;
            }
            &["kind", "sequence", "location", "threadId"]
        }
        "synchronized" | "snapshot-required" => &["kind"],
        _ => return None,
    };
    keep_keys(item.as_object_mut()?, keys);
    Some(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::{edit_access, grant_with, project, selected};
    use crate::grant::{ChatScope, Preset};

    fn ids(list: &Value) -> Vec<&str> {
        let mut ids: Vec<_> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn snapshot_keeps_shared_projects_and_visible_threads_only() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut snapshot = fixtures::world_snapshot();
        snapshot["olderSettled"] = json!({"counts": [{"projectId": "p-other", "count": 3}]});
        snapshot["projectIdentities"] = json!("digest");
        filter_snapshot(&policy, &mut snapshot);
        assert_eq!(ids(&snapshot["projects"]), ["p-ro", "p-shared"]);
        assert_eq!(
            ids(&snapshot["threads"]),
            ["t-other-chat", "t-ro", "t-shared", "t-side", "t-sub"]
        );
        assert_eq!(ids(&snapshot["archivedThreads"]), ["t-archived"]);
        assert!(
            snapshot.get("olderSettled").is_none() && snapshot.get("projectIdentities").is_none()
        );
        assert!(!snapshot.to_string().contains("secret of t-hidden"));
    }

    #[test]
    fn everything_shows_projects_the_host_has_not_listed_and_later_ones() {
        let mut grant = fixtures::grant();
        grant.all_projects = Some(project(Preset::ReadOnly, ChatScope::All));
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        let mut snapshot = fixtures::world_snapshot();
        filter_snapshot(&policy, &mut snapshot);
        assert_eq!(ids(&snapshot["projects"]), ["p-other", "p-ro", "p-shared"]);
        assert!(ids(&snapshot["threads"]).contains(&"t-hidden-sub"));
        let mut view = ShellView::default();
        let later = json!({"kind": "project.updated", "sequence": 11,
            "project": fixtures::project_shell("p-later", "/w/later")});
        assert!(filter_item(&policy, &mut view, later).is_some());
        assert!(view.projects.contains("p-later"));
    }

    #[test]
    fn rows_and_items_keep_only_known_fields() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut thread = fixtures::thread_shell("t-shared", "p-shared", None);
        for (key, value) in [
            ("linkedPullRequest", json!({"url": "https://forge/pr/1"})),
            ("delegatedFrom", json!({"threadId": "t-hidden"})),
            ("tags", json!(["host-only"])),
            ("pinnedAt", json!("x")),
            ("futureField", json!("secret")),
        ] {
            thread[key] = value;
        }
        let mut project = fixtures::project_shell("p-shared", "/w/shared");
        project["repositoryIdentity"] = json!({"remoteUrl": "https://token@forge/x"});
        project["autoPull"] = json!(true);
        let mut snapshot = json!({"schemaVersion": 1, "snapshotSequence": 3, "projects": [project.clone()],
            "threads": [thread.clone()], "archivedThreads": [], "futureCounts": {"p-other": 1}});
        filter_snapshot(&policy, &mut snapshot);
        let kept = |row: &Value, dropped: &[&str]| dropped.iter().all(|k| row.get(*k).is_none());
        assert!(snapshot.get("futureCounts").is_none());
        assert!(kept(
            &snapshot["threads"][0],
            &[
                "linkedPullRequest",
                "delegatedFrom",
                "tags",
                "pinnedAt",
                "futureField"
            ]
        ));
        assert_eq!(snapshot["threads"][0]["title"], "Chat t-shared");
        assert!(kept(
            &snapshot["projects"][0],
            &["repositoryIdentity", "autoPull"]
        ));
        assert_eq!(snapshot["projects"][0]["workspaceRoot"], "/w/shared");

        let mut view = ShellView::default();
        let updated = filter_item(
            &policy,
            &mut view,
            json!({"kind": "thread.updated", "sequence": 4,
            "location": "active", "thread": thread, "extra": "x"}),
        )
        .unwrap();
        assert!(updated.get("extra").is_none());
        assert!(kept(
            &updated["thread"],
            &["linkedPullRequest", "futureField"]
        ));
        let updated = filter_item(
            &policy,
            &mut view,
            json!({"kind": "project.updated", "sequence": 5, "project": project}),
        )
        .unwrap();
        assert!(kept(&updated["project"], &["repositoryIdentity"]));
        assert_eq!(
            filter_item(
                &policy,
                &mut view,
                json!({"kind": "synchronized", "extra": 1})
            ),
            Some(json!({"kind": "synchronized"}))
        );
    }

    /// Commit links and the repository's name, without credentials or folders outside.
    #[test]
    fn repository_identities_lose_credentials_and_outside_roots() {
        let host = fixtures::Host::new();
        let policy = host.policy();
        let identity = |root: &str| {
            json!({"canonicalKey": "forge.example/team/app", "rootPath": root,
                "locator": {"source": "git-remote", "remoteName": "origin",
                    "remoteUrl": "https://bot:ghp_secret@forge.example/team/app.git?token=x", "extra": 1},
                "webUrl": "https://user@forge.example/team/app", "displayName": "team/app",
                "provider": "github", "owner": "team", "name": "app",
                "origin": {"canonicalKey": "forge.example/up/app", "remoteUrl": "git@forge.example:up/app.git"},
                "futureField": "/Users/host"})
        };
        let shown = |identity: Value| {
            let mut project = fixtures::project_shell("p-shared", &host.path("shared"));
            project["repositoryIdentity"] = identity;
            sanitize_project(&policy, &mut project);
            project.get("repositoryIdentity").cloned()
        };
        assert_eq!(
            shown(identity(&host.path("shared"))),
            Some(
                json!({"canonicalKey": "forge.example/team/app", "rootPath": host.path("shared"),
                "locator": {"source": "git-remote", "remoteName": "origin",
                    "remoteUrl": "https://forge.example/team/app.git"},
                "webUrl": "https://forge.example/team/app", "displayName": "team/app",
                "provider": "github", "owner": "team", "name": "app",
                "origin": {"canonicalKey": "forge.example/up/app", "remoteUrl": "forge.example:up/app.git"}})
            )
        );
        // A project inside a larger repository: its root holds the project's folder.
        let above = shown(identity(host.root.to_str().unwrap())).unwrap();
        assert_eq!(above["rootPath"], json!(host.root));
        assert!(
            shown(identity(&host.path("other")))
                .unwrap()
                .get("rootPath")
                .is_none()
        );
        // Remotes on the host itself, and keys T3 took from a remote it could not parse.
        for (key, value) in [
            ("/locator/remoteUrl", json!("/Users/host/mirrors/app.git")),
            ("/locator/remoteUrl", json!("file:///Users/host/app.git")),
            ("/locator/remoteUrl", json!("../app.git")),
            ("/locator/remoteUrl", json!("C:\\repos\\app")),
            ("/canonicalKey", json!("/users/host/mirrors/app.git")),
            (
                "/canonicalKey",
                json!("https://bot:pw@forge.example/team/app"),
            ),
            ("/canonicalKey", json!("c:/repos/app")),
            ("/canonicalKey", json!("../app.git")),
            ("/canonicalKey", json!("app")),
        ] {
            let mut bad = identity(&host.path("shared"));
            *bad.pointer_mut(key).unwrap() = value.clone();
            assert_eq!(shown(bad), None, "{key} {value}");
        }
        let mut local_origin = identity(&host.path("shared"));
        local_origin["origin"] =
            json!({"canonicalKey": "/users/host/up", "remoteUrl": "/Users/host/up"});
        assert!(shown(local_origin).unwrap().get("origin").is_none());
        assert_eq!(shown(json!({"remoteUrl": "https://token@forge/x"})), None);
    }

    #[test]
    fn usage_limit_recovery_rides_on_the_row() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let mut thread = fixtures::thread_shell("t-shared", "p-shared", None);
        let recovery = json!({"runId": "r", "resetAt": "2030-01-01T00:00:00.000Z", "autoResume": true,
            "snooze": false, "requestId": "c"});
        thread["limitRecovery"] = recovery.clone();
        let chat = Policy::new(&grant, &world).thread("t-shared").unwrap().chat;
        sanitize_thread(chat, &mut thread);
        assert_eq!(thread["limitRecovery"], recovery);
    }

    #[test]
    fn organisation_shows_only_where_the_friend_may_organize() {
        use crate::grant::OrganizeAccess;
        let mut grant = fixtures::grant();
        let world = fixtures::world();
        let row = |id: &str, project: &str| {
            let mut thread = fixtures::thread_shell(id, project, None);
            thread["pinnedAt"] = json!("x");
            thread["tags"] = json!(["host"]);
            thread["lastVisitedAt"] = json!("x");
            thread
        };
        let snapshot = || {
            json!({"projects": [], "threads": [row("t-shared", "p-shared"), row("t-ro", "p-ro")],
                "archivedThreads": []})
        };
        let mut plain = snapshot();
        filter_snapshot(&Policy::new(&grant, &world), &mut plain);
        assert!(plain["threads"][0].get("pinnedAt").is_none());

        edit_access(&mut grant, "p-shared", |a| {
            a.organize = OrganizeAccess::Tidy
        });
        let mut organized = snapshot();
        filter_snapshot(&Policy::new(&grant, &world), &mut organized);
        let shared = &organized["threads"][0];
        assert_eq!(shared["id"], "t-shared");
        assert_eq!(shared["pinnedAt"], "x");
        assert_eq!(shared["tags"], json!(["host"]));
        assert!(shared.get("lastVisitedAt").is_none());
        assert!(organized["threads"][1].get("pinnedAt").is_none(), "p-ro");
    }

    #[test]
    fn selected_scope_snapshot() {
        let grant = grant_with([(
            "p-shared",
            project(Preset::Reply, selected(["t-other-chat"])),
        )]);
        let world = fixtures::world();
        let mut snapshot = fixtures::world_snapshot();
        filter_snapshot(&Policy::new(&grant, &world), &mut snapshot);
        assert_eq!(ids(&snapshot["threads"]), ["t-other-chat", "t-side"]);
        assert_eq!(ids(&snapshot["archivedThreads"]), Vec::<&str>::new());
    }

    #[test]
    fn snapshot_judges_parents_from_the_snapshot_itself() {
        // The mirror does not know these threads yet; the snapshot's own rows decide.
        let grant = grant_with([("p-shared", project(Preset::Reply, selected(["t-new"])))]);
        let world = crate::world::World::default();
        let mut snapshot = json!({"projects": [fixtures::project_shell("p-shared", "/w/shared")], "threads": [
            fixtures::thread_shell("t-new", "p-shared", None),
            fixtures::thread_shell("t-new-sub", "p-shared", Some(("t-new", "subagent"))),
            fixtures::thread_shell("t-else", "p-shared", None),
        ], "archivedThreads": []});
        filter_snapshot(&Policy::new(&grant, &world), &mut snapshot);
        assert_eq!(ids(&snapshot["threads"]), ["t-new", "t-new-sub"]);
    }

    #[test]
    fn malformed_rows_are_dropped() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let mut snapshot = json!({"projects": [{"id": "p-shared"}], "threads": [{"id": "t-shared"}, 5], "archivedThreads": "x"});
        filter_snapshot(&Policy::new(&grant, &world), &mut snapshot);
        assert_eq!(snapshot["projects"], json!([]));
        assert_eq!(snapshot["threads"], json!([]));
        let mut not_object = json!([1]);
        filter_snapshot(&Policy::new(&grant, &world), &mut not_object);
        assert_eq!(not_object["threads"], json!([]));
    }

    #[test]
    fn stream_deltas_follow_visibility() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut view = ShellView::default();
        let snapshot = filter_item(
            &policy,
            &mut view,
            fixtures::snapshot_item(fixtures::world_snapshot()),
        )
        .unwrap();
        assert!(snapshot["snapshot"]["threads"].as_array().unwrap().len() == 5);

        let updated = |id: &str, project: &str| json!({"kind": "thread.updated", "sequence": 11, "location": "active", "thread": fixtures::thread_shell(id, project, None)});
        assert!(filter_item(&policy, &mut view, updated("t-shared", "p-shared")).is_some());
        assert!(filter_item(&policy, &mut view, updated("t-hidden", "p-other")).is_none());
        // A shown thread moving to an unshared project disappears.
        let moved = filter_item(&policy, &mut view, updated("t-shared", "p-other")).unwrap();
        assert_eq!(
            moved,
            json!({"kind": "thread.removed", "sequence": 11, "location": "active", "threadId": "t-shared"})
        );
        let removed = |id: &str| json!({"kind": "thread.removed", "sequence": 12, "location": "active", "threadId": id});
        assert!(filter_item(&policy, &mut view, removed("t-hidden")).is_none());
        assert!(filter_item(&policy, &mut view, removed("t-other-chat")).is_some());
        assert!(
            filter_item(&policy, &mut view, removed("t-other-chat")).is_none(),
            "removed once"
        );

        let project = |id: &str, root: &str| json!({"kind": "project.updated", "sequence": 13, "project": fixtures::project_shell(id, root)});
        assert!(filter_item(&policy, &mut view, project("p-other", "/w/other")).is_none());
        assert!(filter_item(&policy, &mut view, project("p-shared", "/w/shared")).is_some());
        let gone = |id: &str| json!({"kind": "project.removed", "sequence": 14, "projectId": id});
        assert!(filter_item(&policy, &mut view, gone("p-other")).is_none());
        assert!(filter_item(&policy, &mut view, gone("p-shared")).is_some());

        assert!(filter_item(&policy, &mut view, json!({"kind": "synchronized"})).is_some());
        assert!(
            filter_item(
                &policy,
                &mut view,
                json!({"kind": "future.kind", "secret": 1})
            )
            .is_none()
        );
        assert!(filter_item(&policy, &mut view, json!({"no": "kind"})).is_none());
    }

    #[test]
    fn enrichment_roots_are_limited_to_shared_projects() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut view = ShellView::default();
        let item = json!({"kind": "snapshot", "resolvedRepositoryIdentityRoots": ["/w/shared", "/w/other"],
            "snapshot": {"projects": [fixtures::project_shell("p-shared", "/w/shared"), fixtures::project_shell("p-other", "/w/other")],
                "threads": [], "archivedThreads": []}});
        let item = filter_item(&policy, &mut view, item).unwrap();
        assert_eq!(
            item["resolvedRepositoryIdentityRoots"],
            json!(["/w/shared"])
        );
        assert_eq!(ids(&item["snapshot"]["projects"]), ["p-shared"]);
    }
}
