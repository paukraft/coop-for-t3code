//! What one friend may do. The host glue maps each source of a friend's access (a share it
//! persisted) onto one grant, joins the sources ([`Grant::join`]), sets what is the friend's
//! own on the result (a pause, the threads they started), and swaps a new value in whenever the
//! host changes one; every decision reads the current one. The per-project
//! settings ([`ProjectAccess`], [`ChatScope`], [`TerminalAccess`]) are the store's own types
//! too, serialized as the store keeps them.

use crate::ids::{ProjectId, ThreadId};
use crate::scope::Scope;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    /// Nothing is visible or allowed while set: the friend is held off (paused by the host, or
    /// hiding what the host shares), whatever the rest says.
    pub paused: bool,
    /// Projects shared one by one. An entry replaces `all_projects` for its project.
    pub projects: BTreeMap<ProjectId, ProjectGrant>,
    /// The grant of every project `projects` does not list, the host's later ones too.
    pub all_projects: Option<ProjectGrant>,
    /// Threads the friend started, by project, whichever source let them. Shown by every source
    /// of their project whatever its chats say, but only while the grant covers the project
    /// ([`Grant::chat`]).
    pub created_threads: BTreeMap<ProjectId, BTreeSet<ThreadId>>,
    pub terminal: TerminalAccess,
    /// Ports the host shares by hand, whatever runs on them.
    pub shared_ports: BTreeSet<u16>,
}

/// What a friend may do in one shared project: what each source sharing it gives the chats it
/// shows, kept apart, so that a chat gets only what the sources showing it give
/// ([`ProjectGrant::chat`]), and only the dev servers of chats a source sharing them shows
/// ([`Grant::serves`]). Editing files and Git are the project's, not a chat's: in force if any
/// source has them on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectGrant {
    /// One per source, never none (identical ones once).
    parts: BTreeSet<Part>,
}

/// One source's share of a project. Ordered only to keep parts in a set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Part {
    chats: ChatScope,
    /// In force: under the approval cap, without what bypasses the agent.
    access: ProjectAccess,
    /// The source holds the friend's agent work to approval.
    capped: bool,
    /// The dev servers it shares: every one but these ports. `None`: none.
    dev_servers: Option<BTreeSet<u16>>,
}

impl Part {
    /// Whether it shows a chat with `lineage`, `started` saying whether the friend started one
    /// of its chats.
    fn shows(&self, lineage: &[&str], started: bool) -> bool {
        started || lineage.iter().any(|thread| self.chats.contains(thread))
    }
}

/// What a friend may do in one chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatAccess {
    /// In force on the chat: its level and organizing, the most the sources showing it give;
    /// editing files and Git, the project's.
    pub access: ProjectAccess,
    /// Agent work the friend starts on the chat is held to approval mode and cannot be
    /// escalated: unless a source free of the cap shows it at its level. So neither a level nor
    /// a chat that only capped sources grant is ever free of it.
    pub requires_approval: bool,
}

/// What a friend may do in one shared project, as the host set it. Every field defaults to the
/// least, so a share stored before a field existed keeps exactly its meaning. What is stored is
/// not always in force: see [`ProjectGrant::new`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectAccess {
    /// The chats level (v1's preset, its wire values unchanged).
    pub preset: Preset,
    pub organize: OrganizeAccess,
    /// Write files directly, without the host's agent.
    pub files: bool,
    pub git: GitAccess,
}

/// Ordered from least to most capable.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OrganizeAccess {
    #[default]
    Off,
    /// Settle, archive, pin, snooze, tag and reorder chats.
    Tidy,
    TidyAndDelete,
}

/// Ordered from least to most capable.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum GitAccess {
    #[default]
    Off,
    /// Commit and branch. T3 Code reaches no remote for it; hooks the repository runs may.
    Local,
    /// Also everything that can reach a remote with the host's credentials: push, pull, new
    /// worktrees (they fetch bases and clone submodules) and pull requests.
    LocalAndPush,
}

/// One capability a request can need on the project it targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cap {
    Organize,
    Delete,
    Files,
    GitLocal,
    GitPush,
}

impl Cap {
    /// Acts on the host's machine without going through the host's agent, so the approval cap
    /// cannot hold it: off whatever a source stores while it holds the friend to approval.
    pub fn bypasses_agent(self) -> bool {
        matches!(self, Cap::Files | Cap::GitLocal | Cap::GitPush)
    }

    /// The T3 Code scope the capability's RPCs need, named in denials.
    pub fn scope(self) -> Scope {
        match self {
            Cap::Organize | Cap::Delete => Scope::OrchestrationOperate,
            Cap::Files => Scope::FilesystemWrite,
            Cap::GitLocal | Cap::GitPush => Scope::SourceControlWrite,
        }
    }

    /// What the capability lets a friend do, for denials ("… isn't allowed").
    pub fn feature(self) -> &'static str {
        match self {
            Cap::Organize => "Organizing chats",
            Cap::Delete => "Deleting chats",
            Cap::Files => "Editing files",
            Cap::GitLocal => "Git",
            Cap::GitPush => {
                "Git that reaches your remotes (push, pull, new worktrees, pull requests)"
            }
        }
    }
}

impl ProjectAccess {
    /// Whether `cap` is switched on here.
    pub fn stores(self, cap: Cap) -> bool {
        match cap {
            Cap::Organize => self.organize >= OrganizeAccess::Tidy,
            Cap::Delete => self.organize >= OrganizeAccess::TidyAndDelete,
            Cap::Files => self.files,
            Cap::GitLocal => self.git >= GitAccess::Local,
            Cap::GitPush => self.git >= GitAccess::LocalAndPush,
        }
    }

    /// With every capability that bypasses the agent off.
    fn without_bypassing(self) -> ProjectAccess {
        ProjectAccess {
            files: false,
            git: GitAccess::Off,
            ..self
        }
    }

    /// Per field the more capable.
    fn join(self, other: ProjectAccess) -> ProjectAccess {
        ProjectAccess {
            preset: self.preset.max(other.preset),
            organize: self.organize.max(other.organize),
            files: self.files || other.files,
            git: self.git.max(other.git),
        }
    }
}

/// Ordered from least to most capable.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    #[default]
    ReadOnly,
    Reply,
    ReplyAndNewChats,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "threadIds", rename_all = "camelCase")]
pub enum ChatScope {
    #[default]
    All,
    Selected(BTreeSet<ThreadId>),
}

impl ChatScope {
    /// Whether the thread is one of these.
    fn contains(&self, thread: &str) -> bool {
        match self {
            ChatScope::All => true,
            ChatScope::Selected(ids) => ids.contains(thread),
        }
    }
}

/// Ordered from least to most capable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalAccess {
    #[default]
    Off,
    View,
    Control,
}

impl Grant {
    /// The grant of a friend who is held off: nothing visible or allowed.
    pub fn held_off() -> Grant {
        Grant {
            paused: true,
            ..Grant::default()
        }
    }

    /// The project's grant: its own entry, else `all_projects`; nothing while paused. Every
    /// decision about a project reads it here.
    pub fn project(&self, id: &str) -> Option<&ProjectGrant> {
        if self.paused {
            None
        } else {
            self.projects.get(id).or(self.all_projects.as_ref())
        }
    }

    /// Every project grant in force, `all_projects` among them whether or not the host has a
    /// project it applies to now; none while paused. For unions a friend's client is told of,
    /// which may claim what no project the host has allows (the proxy checks each request
    /// against its target), never what no grant allows.
    pub fn grants(&self) -> impl Iterator<Item = &ProjectGrant> {
        self.projects
            .values()
            .chain(&self.all_projects)
            .filter(|_| !self.paused)
    }

    /// Whether `cap` is in force in the project: shared, unpaused and on in some source, under
    /// its approval cap. All of the project's for what bypasses the agent; for what is a chat's,
    /// only some chat's (every chat's: [`crate::policy::Policy::require`]).
    pub fn allows(&self, project: &str, cap: Cap) -> bool {
        self.project(project).is_some_and(|p| p.most().stores(cap))
    }

    /// Whether `cap` is in force somewhere, on some chat of some project grant (see
    /// [`Grant::grants`]).
    pub fn allows_anywhere(&self, cap: Cap) -> bool {
        self.grants().any(|p| p.most().stores(cap))
    }

    /// Whether agent work in a chat the friend starts in the project is held to approval mode.
    /// A project they have no grant for (or a paused grant) counts as held.
    pub fn new_chat_requires_approval(&self, project: &str) -> bool {
        self.project(project)
            .is_none_or(|p| p.new_chat().requires_approval)
    }

    /// What the friend may do in a chat of `project`, `lineage` being the chat and the chats of
    /// the project it is nested in: what the sources that show one of them give. A chat the
    /// friend started in the lineage is shown by every source. `None`: the chat is hidden.
    pub fn chat(&self, project: &str, lineage: &[&str]) -> Option<ChatAccess> {
        let grant = self.project(project)?;
        if self.started(project, lineage) {
            Some(grant.new_chat())
        } else {
            grant.chat(lineage)
        }
    }

    /// Whether a dev server on `port` of `project` is shared, `lineages` being those of the
    /// chats it runs for (none: it runs in the project's root): some source shares the
    /// project's dev servers but `port`, and shows each of those chats ([`Grant::chat`]).
    pub fn serves(&self, project: &str, port: u16, lineages: &[Vec<&str>]) -> bool {
        self.project(project).is_some_and(|grant| {
            grant.parts.iter().any(|part| {
                part.dev_servers
                    .as_ref()
                    .is_some_and(|excluded| !excluded.contains(&port))
                    && lineages
                        .iter()
                        .all(|lineage| part.shows(lineage, self.started(project, lineage)))
            })
        })
    }

    /// Whether the friend started a chat of `lineage` in `project`.
    fn started(&self, project: &str, lineage: &[&str]) -> bool {
        self.created_threads
            .get(project)
            .is_some_and(|threads| lineage.iter().any(|thread| threads.contains(*thread)))
    }

    /// Every thread the friend started in a project the grant covers, deleted ones included.
    pub fn created(&self) -> impl Iterator<Item = &ThreadId> {
        self.created_threads
            .iter()
            .filter(|(project, _)| self.project(project.as_str()).is_some())
            .flat_map(|(_, threads)| threads)
    }

    /// What two sources of access give together: friend-wide settings the more capable, and per
    /// project what each side gives it, listed or through `all_projects`, so listing a project
    /// on one side never lowers what "everything" on the other gives it. A project's sources
    /// stay apart ([`ProjectGrant`]). `Grant::default()` adds nothing, so any number of sources
    /// fold from it, in any order.
    ///
    /// Sources are shares: neither is paused nor has threads of the friend's. Both are the
    /// friend's, set on the joined result.
    pub fn join(mut self, mut other: Grant) -> Grant {
        debug_assert!(
            !self.paused && !other.paused,
            "a pause is the friend's, not a source's"
        );
        debug_assert!(
            self.created_threads.is_empty() && other.created_threads.is_empty(),
            "threads the friend started are the friend's, not a source's"
        );
        let ids: BTreeSet<ProjectId> = self
            .projects
            .keys()
            .chain(other.projects.keys())
            .cloned()
            .collect();
        let mut projects = BTreeMap::new();
        for id in ids {
            let mine = self
                .projects
                .remove(&id)
                .or_else(|| self.all_projects.clone());
            let theirs = other
                .projects
                .remove(&id)
                .or_else(|| other.all_projects.clone());
            if let Some(joined) = ProjectGrant::join_either(mine, theirs) {
                projects.insert(id, joined);
            }
        }
        let mut shared_ports = self.shared_ports;
        shared_ports.extend(other.shared_ports);
        Grant {
            paused: false,
            projects,
            all_projects: ProjectGrant::join_either(self.all_projects, other.all_projects),
            created_threads: BTreeMap::new(),
            terminal: self.terminal.max(other.terminal),
            shared_ports,
        }
    }

    /// Whether `new` differs from this grant only by threads the friend started since: the one
    /// change that neither narrows the share nor needs a client to resync.
    pub fn only_created_threads_added(&self, new: &Grant) -> bool {
        let shares = |g: &Grant| Grant {
            created_threads: BTreeMap::new(),
            ..g.clone()
        };
        shares(self) == shares(new)
            && self.created_threads.iter().all(|(project, threads)| {
                new.created_threads
                    .get(project)
                    .is_some_and(|now| now.is_superset(threads))
            })
    }
}

impl ProjectGrant {
    /// One source's grant: `access` as it stores it, with what bypasses the agent off where
    /// `require_approval` holds the friend's agent work to approval, on `chats`; no dev servers.
    pub fn new(access: ProjectAccess, require_approval: bool, chats: ChatScope) -> ProjectGrant {
        let access = if require_approval {
            access.without_bypassing()
        } else {
            access
        };
        ProjectGrant {
            parts: BTreeSet::from([Part {
                chats,
                access,
                capped: require_approval,
                dev_servers: None,
            }]),
        }
    }

    /// The source sharing the dev servers of the chats it shows, but those on `excluded` ports.
    pub fn with_dev_servers(self, excluded: BTreeSet<u16>) -> ProjectGrant {
        ProjectGrant {
            parts: self
                .parts
                .into_iter()
                .map(|part| Part {
                    dev_servers: Some(excluded.clone()),
                    ..part
                })
                .collect(),
        }
    }

    /// What the friend may do in a chat here, `lineage` being the chat and the chats it is
    /// nested in: what the sources that show one of them give. `None`: no source shows it.
    pub fn chat(&self, lineage: &[&str]) -> Option<ChatAccess> {
        self.resolve(self.parts.iter().filter(|part| part.shows(lineage, false)))
    }

    /// What a chat every source shows gets: one the friend starts here.
    pub fn new_chat(&self) -> ChatAccess {
        self.resolve(self.parts.iter())
            .expect("a project grant has a source")
    }

    /// The most any chat here gets, a new one's ([`ProjectGrant::new_chat`]).
    pub fn most(&self) -> ProjectAccess {
        self.new_chat().access
    }

    /// Whether some source shares dev servers here.
    pub fn shares_dev_servers(&self) -> bool {
        self.parts.iter().any(|part| part.dev_servers.is_some())
    }

    /// Whether some source shows every chat of the project.
    pub fn shows_every_chat(&self) -> bool {
        self.parts.iter().any(|part| part.chats == ChatScope::All)
    }

    /// Whether `cap` is unavailable here because of the approval cap: it bypasses the agent, no
    /// source free of the cap has it on, and some source holds the friend to approval, which
    /// nothing that bypasses the agent could be held to. Says nothing of whether a capped
    /// source switched it on.
    pub fn holds(&self, cap: Cap) -> bool {
        cap.bypasses_agent()
            && !self.most().stores(cap)
            && self.parts.iter().any(|part| part.capped)
    }

    /// What `showing` (some of this project's sources) give a chat they show: its level and
    /// organizing the most of theirs, editing files and Git the project's. `None` if none.
    fn resolve<'p>(&self, showing: impl Iterator<Item = &'p Part>) -> Option<ChatAccess> {
        let showing: Vec<&Part> = showing.collect();
        let chat = showing
            .iter()
            .map(|part| part.access)
            .reduce(ProjectAccess::join)?;
        let project = self
            .parts
            .iter()
            .map(|part| part.access)
            .fold(ProjectAccess::default(), ProjectAccess::join);
        let access = ProjectAccess {
            files: project.files,
            git: project.git,
            ..chat
        };
        let requires_approval = !showing
            .iter()
            .any(|part| !part.capped && part.access.preset == access.preset);
        Some(ChatAccess {
            access,
            requires_approval,
        })
    }

    /// What one side, the other or both give a project.
    fn join_either(a: Option<ProjectGrant>, b: Option<ProjectGrant>) -> Option<ProjectGrant> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.join(b)),
            (a, b) => a.or(b),
        }
    }

    /// Two sources' grants for one project: both sides' sources.
    fn join(mut self, other: ProjectGrant) -> ProjectGrant {
        self.parts.extend(other.parts);
        self
    }
}

/// Helpers for tests, this crate's and (feature `test-support`) its users'.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;

    /// Just the chats level `preset`, every other capability off.
    pub fn preset(preset: Preset) -> ProjectAccess {
        ProjectAccess {
            preset,
            ..ProjectAccess::default()
        }
    }

    pub fn project(level: Preset, chats: ChatScope) -> ProjectGrant {
        with_access(preset(level), chats)
    }

    /// Every capability a project can grant.
    pub fn everything() -> ProjectAccess {
        ProjectAccess {
            preset: Preset::ReplyAndNewChats,
            organize: OrganizeAccess::TidyAndDelete,
            files: true,
            git: GitAccess::LocalAndPush,
        }
    }

    pub fn with_access(access: ProjectAccess, chats: ChatScope) -> ProjectGrant {
        ProjectGrant::new(access, false, chats)
    }

    pub fn selected<const N: usize>(ids: [&str; N]) -> ChatScope {
        ChatScope::Selected(ids.into_iter().map(ThreadId::new).collect())
    }

    pub fn grant_with<const N: usize>(projects: [(&str, ProjectGrant); N]) -> Grant {
        Grant {
            projects: projects
                .into_iter()
                .map(|(id, p)| (ProjectId::new(id), p))
                .collect(),
            ..Grant::default()
        }
    }

    /// Every source of `project` storing what `edit` makes of its access, under its approval
    /// cap.
    pub fn edit_access(grant: &mut Grant, project: &str, mut edit: impl FnMut(&mut ProjectAccess)) {
        edit_parts(grant, project, |part| {
            edit(&mut part.access);
            if part.capped {
                part.access = part.access.without_bypassing();
            }
        });
    }

    /// Every source of `project` showing `chats`.
    pub fn show(grant: &mut Grant, project: &str, chats: ChatScope) {
        edit_parts(grant, project, |part| part.chats = chats.clone());
    }

    /// Holds `project` to approval, as sources with the cap would.
    pub fn cap(grant: &mut Grant, project: &str) {
        edit_parts(grant, project, |part| {
            part.access = part.access.without_bypassing();
            part.capped = true;
        });
    }

    /// Holds every project to approval.
    pub fn cap_all(grant: &mut Grant) {
        let projects: Vec<_> = grant.projects.keys().cloned().collect();
        for project in projects {
            cap(grant, project.as_str());
        }
    }

    /// Every source of every project sharing its dev servers.
    pub fn share_dev_servers(grant: &mut Grant) {
        for p in grant.projects.values_mut() {
            *p = p.clone().with_dev_servers(BTreeSet::new());
        }
    }

    fn edit_parts(grant: &mut Grant, project: &str, mut edit: impl FnMut(&mut Part)) {
        let p = grant.projects.get_mut(project).unwrap();
        p.parts = std::mem::take(&mut p.parts)
            .into_iter()
            .map(|mut part| {
                edit(&mut part);
                part
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{everything, grant_with, preset, project, selected, with_access};
    use super::*;

    const CAPS: [Cap; 5] = [
        Cap::Organize,
        Cap::Delete,
        Cap::Files,
        Cap::GitLocal,
        Cap::GitPush,
    ];

    #[test]
    fn levels_include_the_ones_below() {
        let full = everything();
        for cap in CAPS {
            assert!(full.stores(cap), "{cap:?}");
            assert!(!ProjectAccess::default().stores(cap), "{cap:?}");
        }
        let tidy = ProjectAccess {
            organize: OrganizeAccess::Tidy,
            git: GitAccess::Local,
            ..ProjectAccess::default()
        };
        assert!(tidy.stores(Cap::Organize) && !tidy.stores(Cap::Delete));
        assert!(tidy.stores(Cap::GitLocal) && !tidy.stores(Cap::GitPush));
    }

    #[test]
    fn the_masked_fields_are_the_capabilities_that_bypass_the_agent() {
        let masked = everything().without_bypassing();
        for cap in CAPS {
            assert_eq!(masked.stores(cap), !cap.bypasses_agent(), "{cap:?}");
        }
        assert_eq!(masked.preset, Preset::ReplyAndNewChats);
    }

    #[test]
    fn the_approval_cap_masks_what_bypasses_the_agent_and_pause_masks_all() {
        let mut grant = grant_with([
            ("p", with_access(everything(), ChatScope::All)),
            (
                "capped",
                ProjectGrant::new(everything(), true, ChatScope::All),
            ),
        ]);
        assert!(grant.allows("p", Cap::Files) && !grant.allows("q", Cap::Files));
        assert!(
            !grant.new_chat_requires_approval("p")
                && grant.new_chat_requires_approval("capped")
                && grant.new_chat_requires_approval("q")
        );
        let capped = &grant.projects["capped"];
        for cap in [Cap::Files, Cap::GitLocal, Cap::GitPush] {
            assert!(grant.allows("p", cap), "{cap:?}");
            assert!(!grant.allows("capped", cap) && capped.holds(cap), "{cap:?}");
        }
        assert!(grant.allows("capped", Cap::Organize) && grant.allows("capped", Cap::Delete));
        assert!(!capped.holds(Cap::Organize));
        assert_eq!(capped.most().preset, Preset::ReplyAndNewChats);
        grant.paused = true;
        assert!(!grant.allows_anywhere(Cap::Organize));
        assert!(
            grant.new_chat_requires_approval("p"),
            "a paused grant holds everything"
        );
        assert_eq!(Grant::held_off().project("p"), None);
    }

    #[test]
    fn a_source_showing_no_chats_allows_only_what_it_has_on() {
        let none = || ChatScope::Selected(BTreeSet::new());
        let read_only = grant_with([("p", project(Preset::ReadOnly, none()))]);
        let capped = grant_with([("p", ProjectGrant::new(everything(), true, none()))]);
        for cap in CAPS {
            assert!(!read_only.allows("p", cap), "{cap:?}");
            assert_eq!(capped.allows("p", cap), !cap.bypasses_agent(), "{cap:?}");
        }
    }

    #[test]
    fn stored_access_reads_v1_and_writes_explicit_values() {
        let v1: ProjectAccess = serde_json::from_str(r#"{"preset":"reply"}"#).unwrap();
        assert_eq!(
            v1,
            ProjectAccess {
                preset: Preset::Reply,
                ..ProjectAccess::default()
            }
        );
        let full = serde_json::to_value(everything()).unwrap();
        assert_eq!(
            full,
            serde_json::json!({"preset": "replyAndNewChats", "organize": "tidyAndDelete",
                "files": true, "git": "localAndPush"})
        );
    }

    fn source(access: ProjectAccess, require_approval: bool, chats: ChatScope) -> ProjectGrant {
        ProjectGrant::new(access, require_approval, chats)
    }

    #[test]
    fn join_takes_the_more_capable_of_every_friend_wide_setting() {
        let forever = Grant {
            terminal: TerminalAccess::View,
            shared_ports: BTreeSet::from([9000]),
            ..grant_with([("a", project(Preset::Reply, ChatScope::All))])
        };
        let session = Grant {
            terminal: TerminalAccess::Control,
            shared_ports: BTreeSet::from([3000]),
            ..grant_with([("b", project(Preset::ReadOnly, ChatScope::All))])
        };
        let joined = forever.clone().join(session.clone());
        assert_eq!(joined.terminal, TerminalAccess::Control);
        assert_eq!(joined.shared_ports, BTreeSet::from([3000, 9000]));
        assert_eq!(joined.projects.keys().count(), 2);
        assert_eq!(forever.clone().join(Grant::default()), forever);
        assert_eq!(Grant::default().join(session.clone()), session);
    }

    #[test]
    fn a_dev_server_is_shared_only_by_a_source_sharing_it_that_shows_its_chats() {
        let dev = |chats, excluded: &[u16]| {
            project(Preset::ReadOnly, chats).with_dev_servers(excluded.iter().copied().collect())
        };
        // Forever share: every chat, dev servers but :5173 (chat `a`'s). Session: chat `b`.
        let forever = grant_with([("p", dev(ChatScope::All, &[5173]))]);
        let session = grant_with([("p", dev(selected(["b"]), &[]))]);
        let joined = forever.clone().join(session);
        assert!(joined.projects["p"].shares_dev_servers());
        assert!(
            !joined.serves("p", 5173, &[vec!["a"]]),
            "excluded where `a` shows"
        );
        assert!(joined.serves("p", 5173, &[vec!["b"]]) && joined.serves("p", 3000, &[vec!["a"]]));
        assert!(
            forever.serves("p", 3000, &[]) && !forever.serves("p", 5173, &[]),
            "in the root"
        );
        // A session showing `a` shares it.
        let joined = forever.join(grant_with([("p", dev(selected(["a"]), &[]))]));
        assert!(joined.serves("p", 5173, &[vec!["a-sub", "a"]]));
        // A source without dev servers shares none. A chat the friend started, every source shows.
        let mut off = grant_with([("p", project(Preset::Reply, ChatScope::All))])
            .join(grant_with([("p", dev(selected(["b"]), &[]))]));
        off.created_threads = created(&[("p", "mine")]);
        assert!(!off.serves("p", 5173, &[vec!["a"]]));
        assert!(off.serves("p", 5173, &[vec!["mine"]]) && !off.serves("q", 5173, &[]));
    }

    #[test]
    fn join_keeps_a_capped_sources_project_capped_and_masked() {
        // Forever share: A = Reply + Files, capped. Session: B = everything, uncapped.
        let reply_and_files = ProjectAccess {
            files: true,
            ..preset(Preset::Reply)
        };
        let forever = grant_with([("a", source(reply_and_files, true, ChatScope::All))]);
        let session = grant_with([("b", with_access(everything(), ChatScope::All))]);
        let joined = forever.join(session);
        assert!(joined.new_chat_requires_approval("a") && !joined.allows("a", Cap::Files));
        assert!(joined.projects["a"].holds(Cap::Files));
        assert_eq!(joined.projects["a"].most(), preset(Preset::Reply));
        assert!(!joined.new_chat_requires_approval("b"));
        assert_eq!(joined.projects["b"].most(), everything());
    }

    /// What `grant` gives the chat `thread` of project `p`, nested in nothing.
    fn level(grant: &Grant, thread: &str) -> Option<Preset> {
        grant.chat("p", &[thread]).map(|chat| chat.access.preset)
    }

    fn shows(grant: &Grant, project: &str, thread: &str) -> bool {
        grant.chat(project, &[thread]).is_some()
    }

    #[test]
    fn a_chat_gets_only_what_the_sources_showing_it_give() {
        // Forever share: every chat, read-only. Session: chat `x`, reply, tidying.
        let forever = grant_with([("p", project(Preset::ReadOnly, ChatScope::All))]);
        let reply_and_tidy = ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..preset(Preset::Reply)
        };
        let session = grant_with([("p", with_access(reply_and_tidy, selected(["x"])))]);
        let joined = forever.clone().join(session.clone());
        assert_eq!(joined, session.join(forever), "in either order");
        assert_eq!(level(&joined, "x"), Some(Preset::Reply));
        assert_eq!(
            level(&joined, "y"),
            Some(Preset::ReadOnly),
            "not reply everywhere"
        );
        let organizes = |thread| {
            joined
                .chat("p", &[thread])
                .unwrap()
                .access
                .stores(Cap::Organize)
        };
        assert!(organizes("x") && !organizes("y"));
        assert!(joined.allows("p", Cap::Organize) && !joined.allows("p", Cap::Delete));
        // A chat nested in `x` is shown by the session too.
        assert_eq!(
            joined.chat("p", &["x-sub", "x"]).unwrap().access.preset,
            Preset::Reply
        );
        // A chat the friend started, every source shows.
        let mut mine = joined.clone();
        mine.created_threads = created(&[("p", "mine")]);
        assert_eq!(level(&mine, "mine"), Some(Preset::Reply));
        assert_eq!(level(&mine, "y"), Some(Preset::ReadOnly));
    }

    #[test]
    fn a_narrow_forever_share_is_not_widened_by_a_wide_session() {
        // Session: every chat, read-only. Forever share: chat `x`, reply.
        let session = grant_with([("p", project(Preset::ReadOnly, ChatScope::All))]);
        let forever = grant_with([("p", project(Preset::Reply, selected(["x"])))]);
        let joined = forever.join(session);
        assert_eq!(level(&joined, "x"), Some(Preset::Reply));
        assert_eq!(level(&joined, "y"), Some(Preset::ReadOnly));
        assert!(joined.projects["p"].shows_every_chat());
    }

    #[test]
    fn files_and_git_are_the_projects_whichever_chat() {
        // Forever share: every chat, read-only with files. Session: chat `x`, reply, capped.
        let files = ProjectAccess {
            files: true,
            ..preset(Preset::ReadOnly)
        };
        let forever = grant_with([("p", with_access(files, ChatScope::All))]);
        let session = grant_with([("p", source(everything(), true, selected(["x"])))]);
        let joined = forever.join(session);
        assert!(joined.allows("p", Cap::Files) && !joined.allows("p", Cap::GitLocal));
        for thread in ["x", "y"] {
            let chat = joined.chat("p", &[thread]).unwrap();
            assert!(chat.access.stores(Cap::Files) && !chat.access.stores(Cap::GitLocal));
        }
        assert!(joined.projects["p"].holds(Cap::GitLocal));
        assert!(!joined.projects["p"].holds(Cap::Files));
    }

    #[test]
    fn the_approval_cap_is_lifted_per_chat_by_the_sources_showing_it() {
        let requires =
            |grant: &Grant, thread| grant.chat("p", &[thread]).unwrap().requires_approval;
        // Forever share: every chat, reply, capped. Session: chat `x`, reply, free.
        let forever = grant_with([("p", source(preset(Preset::Reply), true, ChatScope::All))]);
        let session = grant_with([("p", source(preset(Preset::Reply), false, selected(["x"])))]);
        let joined = forever.join(session.clone());
        assert!(!requires(&joined, "x") && requires(&joined, "y"));
        // A chat the friend starts the session shows too, as it would alone.
        assert!(!joined.new_chat_requires_approval("p"));
        // A capped source at a higher level caps the chats it raises.
        let higher = grant_with([(
            "p",
            source(preset(Preset::ReplyAndNewChats), true, selected(["x"])),
        )]);
        let joined = session.clone().join(higher);
        assert!(requires(&joined, "x"));
        // A free source at a lower level frees nothing a capped one raises.
        let lower = grant_with([("p", source(preset(Preset::ReadOnly), false, ChatScope::All))]);
        let capped_x = grant_with([("p", source(preset(Preset::Reply), true, selected(["x"])))]);
        let joined = lower.join(capped_x);
        assert!(requires(&joined, "x") && !requires(&joined, "y"));
    }

    /// One source as it was set: what it stores, whether it holds the friend to approval, and
    /// its grant.
    #[derive(Debug)]
    struct Source {
        access: ProjectAccess,
        require_approval: bool,
        grant: ProjectGrant,
    }

    /// Every way the sources can differ where the cap is concerned, degenerate chat selections
    /// among them: none, one, overlapping and disjoint ones.
    fn sources() -> Vec<Source> {
        let mut all = Vec::new();
        for p in [Preset::ReadOnly, Preset::Reply, Preset::ReplyAndNewChats] {
            for require_approval in [false, true] {
                for chats in [
                    ChatScope::All,
                    selected([]),
                    selected(["t1"]),
                    selected(["t1", "t2"]),
                    selected(["t2"]),
                ] {
                    for access in [
                        preset(p),
                        ProjectAccess {
                            preset: p,
                            ..everything()
                        },
                    ] {
                        let grant = source(access, require_approval, chats.clone());
                        all.push(Source {
                            access,
                            require_approval,
                            grant,
                        });
                    }
                }
            }
        }
        all
    }

    #[test]
    fn the_join_is_associative_and_commutative() {
        let sources: Vec<_> = sources().into_iter().map(|s| s.grant).collect();
        for a in &sources {
            for b in &sources {
                assert_eq!(a.clone().join(b.clone()), b.clone().join(a.clone()));
                for c in &sources {
                    assert_eq!(
                        a.clone().join(b.clone()).join(c.clone()),
                        a.clone().join(b.clone().join(c.clone())),
                        "{a:?} {b:?} {c:?}"
                    );
                }
            }
        }
    }

    /// Stated over how each source was set, not over the join's own bookkeeping: a chat gets
    /// the most the sources showing it store, what bypasses the agent only from a source free
    /// of the cap (any source of the project), and is free of the cap only where a free source
    /// showing it stores its level.
    #[test]
    fn a_chat_gets_exactly_what_the_sources_showing_it_store() {
        let sources = sources();
        for a in &sources {
            for b in &sources {
                for c in &sources {
                    let all = [a, b, c];
                    let joined = a.grant.clone().join(b.grant.clone()).join(c.grant.clone());
                    for thread in ["t1", "t2", "t3"] {
                        let showing: Vec<_> = all
                            .iter()
                            .filter(|s| s.grant.chat(&[thread]).is_some())
                            .collect();
                        let chat = joined.chat(&[thread]);
                        let Some(top) = showing.iter().map(|s| s.access.preset).max() else {
                            assert_eq!(chat, None, "{thread}: {a:?} {b:?} {c:?}");
                            continue;
                        };
                        let chat = chat.unwrap();
                        assert_eq!(chat.access.preset, top);
                        assert_eq!(
                            chat.access.organize,
                            showing.iter().map(|s| s.access.organize).max().unwrap()
                        );
                        for cap in CAPS.into_iter().filter(|c| c.bypasses_agent()) {
                            assert_eq!(
                                chat.access.stores(cap),
                                all.iter()
                                    .any(|s| !s.require_approval && s.access.stores(cap)),
                                "{cap:?} {a:?} {b:?} {c:?}"
                            );
                        }
                        assert_eq!(
                            chat.requires_approval,
                            !showing
                                .iter()
                                .any(|s| !s.require_approval && s.access.preset == top),
                            "{thread}: {a:?} {b:?} {c:?}"
                        );
                    }
                }
            }
        }
    }

    fn everything_but(listed: Option<(&str, ProjectGrant)>, all: ProjectGrant) -> Grant {
        Grant {
            all_projects: Some(all),
            ..match listed {
                Some((id, p)) => grant_with([(id, p)]),
                None => Grant::default(),
            }
        }
    }

    #[test]
    fn all_projects_covers_every_project_not_listed_and_a_listed_one_replaces_it() {
        let mut grant = everything_but(
            Some(("a", project(Preset::Reply, ChatScope::All))),
            with_access(everything(), ChatScope::All),
        );
        assert!(grant.allows("later", Cap::Files) && !grant.new_chat_requires_approval("later"));
        assert!(!grant.allows("a", Cap::Files) && !grant.allows("a", Cap::Organize));
        assert_eq!(grant.project("a").unwrap().most(), preset(Preset::Reply));
        assert!(grant.allows_anywhere(Cap::GitPush));
        grant.paused = true;
        assert!(grant.project("later").is_none() && !grant.allows_anywhere(Cap::GitPush));
    }

    #[test]
    fn listing_a_project_never_lowers_what_everything_on_another_source_gives_it() {
        // Forever share: everything, free. Session: `a` read-only, capped.
        let forever = everything_but(None, with_access(everything(), ChatScope::All));
        let session = grant_with([("a", source(preset(Preset::ReadOnly), true, ChatScope::All))]);
        let joined = forever.clone().join(session.clone());
        assert_eq!(joined.projects["a"].most(), everything());
        assert!(
            !joined.new_chat_requires_approval("a") && !joined.new_chat_requires_approval("later")
        );
        assert_eq!(joined, session.join(forever), "in either order");

        // Forever share: everything at Reply + Files, capped. Session: `b` in full, free.
        let reply_and_files = ProjectAccess {
            files: true,
            ..preset(Preset::Reply)
        };
        let forever = everything_but(None, source(reply_and_files, true, ChatScope::All));
        let session = grant_with([("b", with_access(everything(), ChatScope::All))]);
        let joined = forever.join(session);
        assert!(!joined.new_chat_requires_approval("b") && joined.allows("b", Cap::Files));
        for other in ["a", "later"] {
            assert!(
                joined.new_chat_requires_approval(other) && !joined.allows(other, Cap::Files),
                "{other}"
            );
            assert_eq!(joined.project(other).unwrap().most(), preset(Preset::Reply));
        }

        // A session sharing everything at a higher level, capped: the level stays capped,
        // also where the forever share lists the project free of the cap.
        let forever = grant_with([("a", with_access(everything(), ChatScope::All))]);
        let session = everything_but(None, source(everything(), true, ChatScope::All));
        let joined = forever.join(session);
        assert!(!joined.new_chat_requires_approval("a") && joined.allows("a", Cap::Files));
        assert!(joined.new_chat_requires_approval("later") && !joined.allows("later", Cap::Files));
        let lower = grant_with([("a", with_access(preset(Preset::Reply), ChatScope::All))]);
        let joined = lower.join(everything_but(
            None,
            source(preset(Preset::ReplyAndNewChats), true, ChatScope::All),
        ));
        assert!(
            joined.new_chat_requires_approval("a"),
            "new chats come only from a capped source"
        );
    }

    fn created(projects: &[(&str, &str)]) -> BTreeMap<ProjectId, BTreeSet<ThreadId>> {
        let mut created: BTreeMap<ProjectId, BTreeSet<ThreadId>> = BTreeMap::new();
        for (project, thread) in projects {
            created
                .entry(ProjectId::new(*project))
                .or_default()
                .insert(ThreadId::new(*thread));
        }
        created
    }

    #[test]
    fn created_threads_count_only_where_the_grant_covers_their_project() {
        let mut grant = grant_with([
            ("a", project(Preset::Reply, ChatScope::All)),
            ("later", project(Preset::ReadOnly, selected(["t1"]))),
        ]);
        let before = grant.clone();
        grant.created_threads = created(&[("a", "mine-a"), ("later", "mine-later")]);
        assert!(shows(&grant, "a", "mine-a"));
        assert!(shows(&grant, "later", "mine-later") && shows(&grant, "later", "t1"));
        assert!(!shows(&grant, "later", "t2"));
        assert!(
            !shows(&grant, "other", "mine-later"),
            "only in its own project"
        );
        assert_eq!(grant.created().count(), 2);
        assert!(before.only_created_threads_added(&grant));
        assert!(!grant.only_created_threads_added(&before));
        let mut fewer = grant.clone();
        fewer.created_threads = created(&[("a", "mine-a")]);
        assert!(!grant.only_created_threads_added(&fewer));
        assert!(fewer.only_created_threads_added(&grant));
        let mut narrower = grant.clone();
        narrower.projects.remove("later");
        assert!(!grant.only_created_threads_added(&narrower));

        // A project no longer covered: its threads count nowhere.
        assert!(!shows(&narrower, "later", "mine-later"));
        assert_eq!(
            narrower.created().map(ThreadId::as_str).collect::<Vec<_>>(),
            ["mine-a"]
        );
        grant.paused = true;
        assert!(!shows(&grant, "a", "mine-a") && grant.created().next().is_none());
    }

    #[test]
    fn the_join_of_whole_grants_is_associative_and_per_project_what_each_side_gives() {
        let some: Vec<ProjectGrant> = sources().into_iter().step_by(7).map(|s| s.grant).collect();
        let mut grants = vec![Grant::default()];
        for p in &some {
            grants.push(grant_with([("a", p.clone())]));
            grants.push(everything_but(None, p.clone()));
            grants.push(everything_but(Some(("b", p.clone())), some[0].clone()));
        }
        for x in &grants {
            for y in &grants {
                let xy = x.clone().join(y.clone());
                for id in ["a", "b", "later"] {
                    assert_eq!(
                        xy.project(id).cloned(),
                        ProjectGrant::join_either(x.project(id).cloned(), y.project(id).cloned()),
                        "{id}: {x:?} {y:?}"
                    );
                }
                for z in &grants {
                    assert_eq!(
                        xy.clone().join(z.clone()),
                        x.clone().join(y.clone().join(z.clone()))
                    );
                }
            }
        }
    }
}
