//! A mirror of the host's own T3 Code state, fed by the glue from an owner-level shell
//! subscription (`orchestration.subscribeShell` without omissions) and the discovered local
//! servers stream, plus the dev servers the host's own scan ties to its projects. Policy
//! resolves thread → project, roots and parents from it.

use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::tunnel::DevServer;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub title: String,
    pub workspace_root: String,
    /// The kind of the forge T3 looks pull requests up on (`repositoryIdentity.provider`), known
    /// only when the identity is the `origin` remote: T3's identity prefers `upstream`, while its
    /// pull request lookups use `origin`, which can be on another forge.
    pub forge: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Active,
    Archive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadInfo {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub title: String,
    pub worktree_path: Option<String>,
    /// Subagents and side chats live inside their parent's view and share its visibility.
    pub inherits_from: Option<ThreadId>,
    /// A side chat, which T3 deletes with its parent (subagents outlive it).
    pub side_chat: bool,
    pub runtime_mode: Option<String>,
    /// The chat's provider instance and options (`modelSelection`), as the shell has them.
    pub model_selection: Value,
    pub location: Location,
}

/// A local server the host's T3 Code discovered, with the thread that started it if known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalServer {
    pub port: u16,
    pub thread_id: Option<ThreadId>,
    pub label: Option<String>,
}

/// One project and its listed threads, for the host's sharing UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectListing {
    pub id: ProjectId,
    pub title: String,
    pub threads: Vec<ThreadListing>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadListing {
    pub id: ThreadId,
    pub title: String,
    pub archived: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MirrorError {
    Malformed(&'static str),
    UnknownKind(String),
}

impl fmt::Display for MirrorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MirrorError::Malformed(what) => write!(f, "malformed {what}"),
            MirrorError::UnknownKind(kind) => write!(f, "unknown shell item kind {kind:?}"),
        }
    }
}

impl std::error::Error for MirrorError {}

#[derive(Clone, Debug, Default)]
pub struct World {
    projects: BTreeMap<ProjectId, ProjectInfo>,
    threads: HashMap<ThreadId, ThreadInfo>,
    /// The sequence at which the mirror first knew each thread.
    known_since: HashMap<ThreadId, u64>,
    servers: Vec<LocalServer>,
    dev_servers: Vec<DevServer>,
    sequence: u64,
}

fn canonical_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| is_canonical(s))
}

impl ProjectInfo {
    pub(crate) fn from_shell(project: &Value) -> Option<ProjectInfo> {
        Some(ProjectInfo {
            id: ProjectId::new(canonical_str(&project["id"])?),
            title: project["title"].as_str().unwrap_or_default().to_owned(),
            workspace_root: canonical_str(&project["workspaceRoot"])?.to_owned(),
            forge: Some(&project["repositoryIdentity"])
                .filter(|identity| identity["locator"]["remoteName"] == "origin")
                .and_then(|identity| identity["provider"].as_str())
                .map(str::to_owned),
        })
    }
}

impl LocalServer {
    /// A `DiscoveredLocalServer`; the thread is its terminal's or the agent's that started it.
    pub(crate) fn from_json(server: &Value) -> Option<LocalServer> {
        let port = server["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)?;
        let thread_id = [
            &server["terminal"]["threadId"],
            &server["agent"]["threadId"],
        ]
        .into_iter()
        .find_map(canonical_str)
        .map(ThreadId::new);
        Some(LocalServer {
            port,
            thread_id,
            label: server["processName"].as_str().map(str::to_owned),
        })
    }
}

impl ThreadInfo {
    pub(crate) fn from_shell(thread: &Value, location: Location) -> Option<ThreadInfo> {
        let lineage = &thread["lineage"];
        let side_chat = lineage["sideChat"] == true;
        let nested = lineage["relationshipToParent"] == "subagent" || side_chat;
        let inherits_from = match (nested, &lineage["parentThreadId"]) {
            (false, _) => None,
            (true, parent) => Some(ThreadId::new(canonical_str(parent)?)),
        };
        let worktree_path = match &thread["worktreePath"] {
            Value::Null => None,
            path => Some(canonical_str(path)?.to_owned()),
        };
        Some(ThreadInfo {
            id: ThreadId::new(canonical_str(&thread["id"])?),
            project_id: ProjectId::new(canonical_str(&thread["projectId"])?),
            title: thread["title"].as_str().unwrap_or_default().to_owned(),
            worktree_path,
            inherits_from,
            side_chat,
            runtime_mode: thread["runtimeMode"].as_str().map(str::to_owned),
            model_selection: thread["modelSelection"].clone(),
            location,
        })
    }
}

fn location(item: &Value) -> Result<Location, MirrorError> {
    match item["location"].as_str() {
        Some("active") => Ok(Location::Active),
        Some("archive") => Ok(Location::Archive),
        _ => Err(MirrorError::Malformed("thread location")),
    }
}

impl World {
    pub fn project(&self, id: &str) -> Option<&ProjectInfo> {
        self.projects.get(id)
    }

    pub fn projects(&self) -> impl Iterator<Item = &ProjectInfo> {
        self.projects.values()
    }

    pub fn thread(&self, id: &str) -> Option<&ThreadInfo> {
        self.threads.get(id)
    }

    pub fn threads(&self) -> impl Iterator<Item = &ThreadInfo> {
        self.threads.values()
    }

    /// The orchestration sequence at which the mirror first knew the thread: a thread T3 makes
    /// after the mirror stood at sequence `s` is first known after `s`, one that existed before
    /// at or before it.
    pub(crate) fn known_since(&self, id: &str) -> Option<u64> {
        self.known_since.get(id).copied()
    }

    pub fn local_servers(&self) -> &[LocalServer] {
        &self.servers
    }

    /// The dev servers the host's scan found ([`crate::attribute`]), one per port.
    pub fn dev_servers(&self) -> &[DevServer] {
        &self.dev_servers
    }

    pub fn set_dev_servers(&mut self, servers: Vec<DevServer>) {
        self.dev_servers = servers;
    }

    /// The latest orchestration sequence seen; absorbed commands answer with it.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Projects with their listed (top-level) threads, for the sharing UI.
    pub fn listing(&self) -> Vec<ProjectListing> {
        self.projects
            .values()
            .map(|project| {
                let mut threads: Vec<_> = self
                    .threads
                    .values()
                    .filter(|t| t.project_id == project.id && t.inherits_from.is_none())
                    .map(|t| ThreadListing {
                        id: t.id.clone(),
                        title: t.title.clone(),
                        archived: t.location == Location::Archive,
                    })
                    .collect();
                threads.sort_by(|a, b| a.id.cmp(&b.id));
                ProjectListing {
                    id: project.id.clone(),
                    title: project.title.clone(),
                    threads,
                }
            })
            .collect()
    }

    /// Applies one item of the owner's `orchestration.subscribeShell` stream.
    pub fn apply_shell_item(&mut self, item: &Value) -> Result<(), MirrorError> {
        let kind = item["kind"]
            .as_str()
            .ok_or(MirrorError::Malformed("shell item"))?;
        match kind {
            "snapshot" => {
                // A snapshot that names resolved roots is an enrichment of some projects, not the
                // whole state (T3's `shellStreamItemsFromInitialSnapshot`).
                if item.get("resolvedRepositoryIdentityRoots").is_some() {
                    for project in item["snapshot"]["projects"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        self.upsert_project(project)?;
                    }
                    Ok(())
                } else {
                    self.apply_shell_snapshot(&item["snapshot"])
                }
            }
            "project.updated" => {
                self.advance(item)?;
                self.upsert_project(&item["project"])
            }
            "project.removed" => {
                self.advance(item)?;
                let id = canonical_str(&item["projectId"])
                    .ok_or(MirrorError::Malformed("project id"))?;
                self.projects.remove(id);
                Ok(())
            }
            "thread.updated" => {
                self.advance(item)?;
                let thread = ThreadInfo::from_shell(&item["thread"], location(item)?)
                    .ok_or(MirrorError::Malformed("thread shell"))?;
                self.known_since
                    .entry(thread.id.clone())
                    .or_insert(self.sequence);
                self.threads.insert(thread.id.clone(), thread);
                Ok(())
            }
            "thread.removed" => {
                self.advance(item)?;
                let at = location(item)?;
                let id =
                    canonical_str(&item["threadId"]).ok_or(MirrorError::Malformed("thread id"))?;
                match at {
                    // T3 says "active" for an archive and a deletion alike: the chat (and the
                    // folder it claims) stays, as archived, until T3 says it is gone
                    // ([`World::forget_deleted`]).
                    Location::Active => {
                        if let Some(thread) = self.threads.get_mut(id) {
                            thread.location = Location::Archive;
                        }
                    }
                    Location::Archive => self.forget_archived(id),
                }
                Ok(())
            }
            "synchronized" | "snapshot-required" => Ok(()),
            other => Err(MirrorError::UnknownKind(other.to_owned())),
        }
    }

    /// Replaces everything with a full shell snapshot (the stream's or `GET /api/orchestration/shell`'s).
    /// T3's stream leaves archived chats out of it: those known stay, unless the snapshot has
    /// them as active (see [`World::apply_archived_snapshot`]).
    pub fn apply_shell_snapshot(&mut self, snapshot: &Value) -> Result<(), MirrorError> {
        let mut projects = BTreeMap::new();
        for project in snapshot["projects"]
            .as_array()
            .ok_or(MirrorError::Malformed("snapshot projects"))?
        {
            let project =
                ProjectInfo::from_shell(project).ok_or(MirrorError::Malformed("project shell"))?;
            projects.insert(project.id.clone(), project);
        }
        let mut threads = HashMap::new();
        for (key, at) in [
            ("threads", Location::Active),
            ("archivedThreads", Location::Archive),
        ] {
            for thread in snapshot[key].as_array().into_iter().flatten() {
                let thread = ThreadInfo::from_shell(thread, at)
                    .ok_or(MirrorError::Malformed("thread shell"))?;
                threads.insert(thread.id.clone(), thread);
            }
        }
        for (id, thread) in &self.threads {
            if thread.location == Location::Archive && !threads.contains_key(id) {
                threads.insert(id.clone(), thread.clone());
            }
        }
        self.sequence = snapshot["snapshotSequence"]
            .as_u64()
            .unwrap_or(self.sequence);
        let sequence = self.sequence;
        self.known_since = threads
            .keys()
            .map(|id| {
                let since = self.known_since.get(id).copied().unwrap_or(sequence);
                (id.clone(), since)
            })
            .collect();
        self.projects = projects;
        self.threads = threads;
        Ok(())
    }

    /// Takes the archived chats from `orchestration.getArchivedShellSnapshot`'s answer, which the
    /// shell stream leaves out. A chat the stream has as active stays so. Returns the chats known
    /// as archived that the answer lacks, which stay until [`World::forget_deleted`].
    pub fn apply_archived_snapshot(
        &mut self,
        snapshot: &Value,
    ) -> Result<Vec<ThreadId>, MirrorError> {
        let archived = snapshot["threads"]
            .as_array()
            .ok_or(MirrorError::Malformed("archived threads"))?
            .iter()
            .map(|thread| {
                ThreadInfo::from_shell(thread, Location::Archive).map(|t| (t.id.clone(), t))
            })
            .collect::<Option<HashMap<_, _>>>()
            .ok_or(MirrorError::Malformed("thread shell"))?;
        let missing = self
            .threads
            .values()
            .filter(|t| t.location == Location::Archive && !archived.contains_key(&t.id))
            .map(|t| t.id.clone())
            .collect();
        for (id, thread) in archived {
            if self
                .threads
                .get(&id)
                .is_some_and(|t| t.location == Location::Active)
            {
                continue;
            }
            self.known_since.entry(id.clone()).or_insert(self.sequence);
            self.threads.insert(id, thread);
        }
        Ok(missing)
    }

    /// Forgets the `asked` chats that `orchestration.getThreadTitles`'s answer lacks, as they are
    /// deleted. One the stream has as active stays until it leaves the stream.
    pub fn forget_deleted(
        &mut self,
        asked: &[ThreadId],
        titles: &Value,
    ) -> Result<(), MirrorError> {
        let titles = titles
            .as_object()
            .ok_or(MirrorError::Malformed("thread titles"))?;
        for id in asked {
            if !titles.contains_key(id.as_str()) {
                self.forget_archived(id.as_str());
            }
        }
        Ok(())
    }

    /// Replaces the discovered servers with one `subscribeDiscoveredLocalServers` item.
    pub fn set_local_servers(&mut self, list: &Value) -> Result<(), MirrorError> {
        let servers = list["servers"]
            .as_array()
            .ok_or(MirrorError::Malformed("server list"))?;
        self.servers = servers
            .iter()
            .map(LocalServer::from_json)
            .collect::<Option<_>>()
            .ok_or(MirrorError::Malformed("local server"))?;
        Ok(())
    }

    fn forget_archived(&mut self, id: &str) {
        if self
            .threads
            .get(id)
            .is_some_and(|t| t.location == Location::Archive)
        {
            self.threads.remove(id);
            self.known_since.remove(id);
        }
    }

    fn upsert_project(&mut self, project: &Value) -> Result<(), MirrorError> {
        let project =
            ProjectInfo::from_shell(project).ok_or(MirrorError::Malformed("project shell"))?;
        self.projects.insert(project.id.clone(), project);
        Ok(())
    }

    fn advance(&mut self, item: &Value) -> Result<(), MirrorError> {
        let sequence = item["sequence"]
            .as_u64()
            .ok_or(MirrorError::Malformed("sequence"))?;
        self.sequence = self.sequence.max(sequence);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use serde_json::json;

    #[test]
    fn snapshot_then_deltas_track_projects_threads_and_sequence() {
        let mut world = World::default();
        world
            .apply_shell_item(&snapshot_item(world_snapshot()))
            .unwrap();
        assert_eq!(
            world.thread("t-shared").unwrap().project_id.as_str(),
            "p-shared"
        );
        assert_eq!(
            world
                .thread("t-sub")
                .unwrap()
                .inherits_from
                .as_ref()
                .unwrap()
                .as_str(),
            "t-shared"
        );
        assert_eq!(
            world.thread("t-archived").unwrap().location,
            Location::Archive
        );
        assert_eq!(world.sequence(), 10);

        world
            .apply_shell_item(
                &json!({"kind": "thread.updated", "sequence": 11, "location": "active",
                "thread": thread_shell("t-new", "p-shared", None)}),
            )
            .unwrap();
        assert!(world.thread("t-new").is_some());
        world
            .apply_shell_item(&json!({"kind": "thread.removed", "sequence": 12, "location": "active", "threadId": "t-new"}))
            .unwrap();
        assert_eq!(world.thread("t-new").unwrap().location, Location::Archive);
        world
            .apply_shell_item(
                &json!({"kind": "project.removed", "sequence": 13, "projectId": "p-other"}),
            )
            .unwrap();
        assert!(world.project("p-other").is_none());
        assert_eq!(world.sequence(), 13);
    }

    /// T3's shell stream sends no archived chats; the feed asks for them apart.
    #[test]
    fn archived_chats_come_apart_and_outlive_later_snapshots() {
        let mut world = World::default();
        let mut active_only = world_snapshot();
        active_only["archivedThreads"] = json!([]);
        world
            .apply_shell_item(&snapshot_item(active_only.clone()))
            .unwrap();
        assert!(world.thread("t-archived").is_none());
        let archived = json!({"schemaVersion": 1, "snapshotSequence": 10, "projects": [],
            "threads": [thread_shell("t-archived", "p-shared", None), thread_shell("t-shared", "p-shared", None)]});
        assert_eq!(world.apply_archived_snapshot(&archived), Ok(vec![]));
        assert_eq!(
            world.thread("t-archived").unwrap().location,
            Location::Archive
        );
        assert_eq!(world.thread("t-shared").unwrap().location, Location::Active);
        world.apply_shell_item(&snapshot_item(active_only)).unwrap();
        assert!(world.thread("t-archived").is_some(), "a resync keeps them");
        assert!(world.apply_archived_snapshot(&json!(null)).is_err());
    }

    #[test]
    fn an_archived_snapshot_names_the_chats_it_lacks_and_keeps_them() {
        let mut world = world();
        let known = world.thread("t-archived").cloned();
        assert_eq!(
            world.apply_archived_snapshot(&json!({"threads": []})),
            Ok(vec![ThreadId::new("t-archived")])
        );
        assert_eq!(world.thread("t-archived").cloned(), known);
        assert_eq!(world.known_since("t-archived"), Some(10));
    }

    #[test]
    fn only_archived_chats_without_a_title_are_forgotten() {
        let asked = ["t-archived", "t-shared"].map(ThreadId::new);
        let mut world = world();
        assert!(world.forget_deleted(&asked, &json!(null)).is_err());
        world
            .forget_deleted(&asked, &json!({"t-archived": ""}))
            .unwrap();
        assert!(world.thread("t-archived").is_some());
        assert_eq!(world.known_since("t-archived"), Some(10));

        world.forget_deleted(&asked, &json!({})).unwrap();
        assert!(world.thread("t-archived").is_none());
        assert_eq!(world.known_since("t-archived"), None);
        assert_eq!(world.thread("t-shared").unwrap().location, Location::Active);
        assert_eq!(world.known_since("t-shared"), Some(10));
    }

    #[test]
    fn enrichment_snapshot_does_not_wipe_threads() {
        let mut world = World::default();
        world
            .apply_shell_item(&snapshot_item(world_snapshot()))
            .unwrap();
        let enrichment = json!({"kind": "snapshot", "resolvedRepositoryIdentityRoots": ["/w/shared"],
            "snapshot": {"projects": [project_shell("p-shared", "/w/shared")], "threads": [], "archivedThreads": []}});
        world.apply_shell_item(&enrichment).unwrap();
        assert!(world.thread("t-shared").is_some());
    }

    #[test]
    fn malformed_and_unknown_items_are_rejected() {
        let mut world = World::default();
        assert_eq!(
            world.apply_shell_item(&json!({"kind": "mystery"})),
            Err(MirrorError::UnknownKind("mystery".into()))
        );
        assert!(
            world
                .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 1}))
                .is_err()
        );
        let untrimmed = json!({"kind": "thread.updated", "sequence": 1, "location": "active",
            "thread": thread_shell(" t", "p-shared", None)});
        assert!(world.apply_shell_item(&untrimmed).is_err());
    }

    #[test]
    fn listing_shows_top_level_threads_per_project() {
        let mut world = World::default();
        world
            .apply_shell_item(&snapshot_item(world_snapshot()))
            .unwrap();
        let listing = world.listing();
        let shared = listing
            .iter()
            .find(|p| p.id.as_str() == "p-shared")
            .unwrap();
        let ids: Vec<_> = shared.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t-archived", "t-other-chat", "t-shared"]);
        assert!(
            shared
                .threads
                .iter()
                .find(|t| t.id.as_str() == "t-archived")
                .unwrap()
                .archived
        );
    }

    #[test]
    fn discovered_servers_map_ports_to_threads() {
        let mut world = World::default();
        world.set_local_servers(&servers_list()).unwrap();
        let servers = world.local_servers();
        assert_eq!(servers[0].thread_id.as_ref().unwrap().as_str(), "t-shared");
        assert_eq!(servers[1].thread_id.as_ref().unwrap().as_str(), "t-hidden");
        assert_eq!(servers[2].thread_id, None);
        assert!(
            world
                .set_local_servers(&json!({"servers": [{"port": 70000}]}))
                .is_err()
        );
    }
}
