//! Who sees what: the current grant read against the host's mirrored state.

use crate::grant::{Cap, ChatAccess, Grant, ProjectGrant};
use crate::ids::ProjectId;
use crate::sandbox::Sandbox;
use crate::scope::Scope;
use crate::world::{ProjectInfo, ThreadInfo, World};
use std::cell::OnceCell;
use std::collections::HashMap;

/// Of a chat's lineage (it and the chats it is nested in) only this many count; the rest is not
/// walked.
const MAX_LINEAGE_DEPTH: usize = 64;

/// The decision context for one frame or request: cheap to build, so the glue makes a new one
/// with the current grant and mirror each time. What it derives from them (the sandbox, the
/// attachment index) is built on first use and kept for its lifetime.
#[derive(Clone)]
pub struct Policy<'a> {
    pub grant: &'a Grant,
    pub world: &'a World,
    sandbox: OnceCell<Sandbox>,
    /// Attachment thread segment → whether every thread with that segment is visible.
    attachment_segments: OnceCell<HashMap<String, bool>>,
}

/// A visible thread: the project it belongs to and what the friend may do there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadAccess<'a> {
    pub project_id: &'a ProjectId,
    pub chat: ChatAccess,
}

/// Why a request is refused. `permission` is the scope the friend would need, so T3 Code shows
/// it as a permission error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    pub permission: Scope,
    pub message: String,
}

impl Denial {
    pub fn new(permission: Scope, message: impl Into<String>) -> Denial {
        Denial {
            permission,
            message: message.into(),
        }
    }

    pub fn not_shared() -> Denial {
        Denial::new(
            Scope::OrchestrationRead,
            "This chat or project is not shared with you.",
        )
    }

    pub fn read_only() -> Denial {
        Denial::new(
            Scope::OrchestrationOperate,
            "The host shared this read-only.",
        )
    }

    pub fn no_new_chats() -> Denial {
        Denial::new(
            Scope::OrchestrationOperate,
            "The host does not let you start chats in this project.",
        )
    }

    pub fn path(permission: Scope) -> Denial {
        Denial::new(
            permission,
            "This path is outside what the host shared with you.",
        )
    }

    pub fn unavailable(permission: Scope) -> Denial {
        Denial::new(permission, "This is not available to friends.")
    }

    /// A request larger than the proxy reads ([`crate::rpc::MAX_CLIENT_FRAME_BYTES`]).
    pub fn too_large() -> Denial {
        Denial::new(
            Scope::OrchestrationOperate,
            "This is too large to send to the host.",
        )
    }

    /// `cap` is off for the project.
    pub fn capability(cap: Cap) -> Denial {
        Denial::new(
            cap.scope(),
            format!("{} isn't allowed in this project.", cap.feature()),
        )
    }

    /// `cap` is on, but the approval cap holds it off.
    pub fn held_by_approval(cap: Cap) -> Denial {
        Denial::new(
            cap.scope(),
            format!(
                "{} is off while the host requires approval for your agent runs.",
                cap.feature()
            ),
        )
    }

    pub fn approval_required() -> Denial {
        Denial::new(
            Scope::OrchestrationOperate,
            "The host requires approval mode for agent runs you start.",
        )
    }
}

impl<'a> Policy<'a> {
    pub fn new(grant: &'a Grant, world: &'a World) -> Policy<'a> {
        Policy {
            grant,
            world,
            sandbox: OnceCell::new(),
            attachment_segments: OnceCell::new(),
        }
    }

    /// A shared project the host still has.
    pub fn project(&self, id: &str) -> Option<(&'a ProjectInfo, &'a ProjectGrant)> {
        Some((self.world.project(id)?, self.grant.project(id)?))
    }

    /// The host's projects shared with the friend, listed or through `all_projects`.
    pub fn shared_projects(&self) -> impl Iterator<Item = &'a ProjectInfo> {
        let (grant, world) = (self.grant, self.world);
        world
            .projects()
            .filter(move |p| grant.project(p.id.as_str()).is_some())
    }

    /// That `cap` is in force on all of the project, or why not: some source has it on
    /// ([`Grant::allows`]), and what is a chat's, every chat of the project the friend sees gets
    /// ([`Policy::chat`]; one they start gets the most, so it too).
    pub fn require(&self, project: &str, cap: Cap) -> Result<(), Denial> {
        let Some((_, grant)) = self.project(project) else {
            return Err(Denial::not_shared());
        };
        let on = grant.most().stores(cap)
            && (cap.bypasses_agent()
                || self
                    .world
                    .threads()
                    .filter(|thread| thread.project_id.as_str() == project)
                    .filter_map(|thread| self.chat(thread, |parent| self.world.thread(parent)))
                    .all(|chat| chat.access.stores(cap)));
        judge(on, grant, cap)
    }

    /// That `cap` is in force on a visible thread, or why not.
    pub fn require_on(&self, thread: &ThreadAccess, cap: Cap) -> Result<(), Denial> {
        let Some((_, grant)) = self.project(thread.project_id.as_str()) else {
            return Err(Denial::not_shared());
        };
        judge(thread.chat.access.stores(cap), grant, cap)
    }

    /// The thread, if the friend may see it. One the mirror does not have is not visible,
    /// whoever started it: T3 keeps a deleted thread's content readable by its id.
    pub fn thread(&self, id: &str) -> Option<ThreadAccess<'a>> {
        let info = self.world.thread(id)?;
        self.chat(info, |parent| self.world.thread(parent))
            .map(|chat| ThreadAccess {
                project_id: &info.project_id,
                chat,
            })
    }

    /// Whether agent work the friend starts on the thread is held to approval mode, by the cap
    /// of the sources showing it. A thread they cannot see counts as held.
    pub fn thread_requires_approval(&self, id: &str) -> bool {
        self.thread(id)
            .is_none_or(|thread| thread.chat.requires_approval)
    }

    /// Whether agent work the friend starts on `thread`, or with `None` in a new chat of
    /// `project`, is held to approval mode.
    pub fn run_requires_approval(&self, project: &str, thread: Option<&str>) -> bool {
        match thread {
            Some(thread) => self.thread_requires_approval(thread),
            None => self.grant.new_chat_requires_approval(project),
        }
    }

    /// What the friend may do in a thread, if they may see it, with parents looked up through
    /// `lookup` (the mirror, or a snapshot being filtered): what the sources that show it, or a
    /// thread of its project it is nested in, give ([`Grant::chat`]).
    pub fn chat<'w>(
        &self,
        thread: &'w ThreadInfo,
        lookup: impl Fn(&str) -> Option<&'w ThreadInfo>,
    ) -> Option<ChatAccess> {
        self.grant
            .chat(thread.project_id.as_str(), &lineage(thread, lookup))
    }

    /// The mirrored thread `id` and the chats of its project it is nested in; nothing if the
    /// mirror does not have it.
    pub(crate) fn lineage(&self, id: &str) -> Vec<&'a str> {
        self.world
            .thread(id)
            .map(|thread| lineage(thread, |parent| self.world.thread(parent)))
            .unwrap_or_default()
    }

    /// The thread's working directory: its worktree, else its project's root.
    pub fn thread_cwd(&self, id: &str) -> Option<&'a str> {
        let access = self.thread(id)?;
        match &self.world.thread(id)?.worktree_path {
            Some(worktree) => Some(worktree),
            None => Some(
                &self
                    .world
                    .project(access.project_id.as_str())?
                    .workspace_root,
            ),
        }
    }

    /// Every project's root and every thread's worktree, canonicalized: a root is closed unless
    /// its project is shared, a worktree unless its thread is visible.
    pub fn sandbox(&self) -> &Sandbox {
        self.sandbox.get_or_init(|| {
            Sandbox::of_world(
                self.world,
                |p| self.grant.project(p.as_str()).is_some(),
                |t| self.thread(t.as_str()).is_some(),
            )
        })
    }

    /// Chat attachment ids start with a slug of their thread (T3's `createAttachmentId`), or
    /// `pending` before their message is sent. Only those of visible threads, and pending ones
    /// (unguessable until their uploader shares them), may be referenced. Slugs are lossy
    /// (`T.Hidden` and `t-hidden` share one), so a slug any hidden thread also has is refused.
    pub fn attachment_allowed(&self, attachment_id: &str) -> bool {
        match attachment_thread_segment(attachment_id) {
            Some(segment) if segment == "pending" => true,
            Some(segment) => self.attachment_segments().get(&segment) == Some(&true),
            None => false,
        }
    }

    fn attachment_segments(&self) -> &HashMap<String, bool> {
        self.attachment_segments.get_or_init(|| {
            let mut segments = HashMap::new();
            for thread in self.world.threads() {
                if let Some(segment) = thread_attachment_segment(thread.id.as_str()) {
                    let visible = self.thread(thread.id.as_str()).is_some();
                    segments
                        .entry(segment)
                        .and_modify(|all: &mut bool| *all &= visible)
                        .or_insert(visible);
                }
            }
            segments
        })
    }
}

/// `thread` and the chats of its project it is nested in, parents looked up through `lookup`.
fn lineage<'w>(
    thread: &'w ThreadInfo,
    lookup: impl Fn(&str) -> Option<&'w ThreadInfo>,
) -> Vec<&'w str> {
    let mut lineage = vec![thread.id.as_str()];
    let mut node = thread;
    while lineage.len() < MAX_LINEAGE_DEPTH {
        match node
            .inherits_from
            .as_ref()
            .and_then(|parent| lookup(parent.as_str()))
        {
            Some(parent) if parent.project_id == thread.project_id => {
                lineage.push(parent.id.as_str());
                node = parent;
            }
            _ => break,
        }
    }
    lineage
}

/// That `cap`, `on` or not where it is asked for in `grant`'s project, is in force, or why not.
fn judge(on: bool, grant: &ProjectGrant, cap: Cap) -> Result<(), Denial> {
    if on {
        Ok(())
    } else if grant.holds(cap) {
        Err(Denial::held_by_approval(cap))
    } else {
        Err(Denial::capability(cap))
    }
}

const ATTACHMENT_SEGMENT_MAX_CHARS: usize = 80;

/// T3's `toSafeThreadAttachmentSegment`.
fn thread_attachment_segment(thread_id: &str) -> Option<String> {
    let mut slug = String::new();
    for c in thread_id.trim().to_lowercase().chars() {
        let keep = c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if keep {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let collapsed = collapse_dashes(&slug);
    let trimmed = collapsed.trim_matches(|c| c == '-' || c == '_');
    let cut: String = trimmed.chars().take(ATTACHMENT_SEGMENT_MAX_CHARS).collect();
    let segment = cut.trim_end_matches(['-', '_']);
    match segment {
        "" => None,
        "pending" => Some("_pending".to_owned()),
        s => Some(s.to_owned()),
    }
}

fn collapse_dashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out
}

/// The thread segment of `<segment>-<uuid>[-<ext>]` (T3's `ATTACHMENT_ID_PATTERN`), lowercase.
fn attachment_thread_segment(id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let split = |s: &str| -> Option<String> {
        let (segment, uuid) = s.len().checked_sub(37).map(|at| (&s[..at], &s[at..]))?;
        let uuid = uuid.strip_prefix('-')?;
        let valid_segment = !segment.is_empty() && segment.split('-').all(|part| !part.is_empty());
        (is_uuid(uuid) && valid_segment).then(|| segment.to_owned())
    };
    split(&id).or_else(|| {
        let (rest, ext) = id.rsplit_once('-')?;
        (!ext.is_empty() && ext.len() <= 10 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then_some(())?;
        split(rest)
    })
}

fn is_uuid(s: &str) -> bool {
    let groups: Vec<_> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::{cap, everything, grant_with, project, selected, with_access};
    use crate::grant::{ChatScope, OrganizeAccess, Preset, ProjectAccess};
    use crate::ids::ThreadId;

    fn add_created(grant: &mut Grant, project: &str, thread: &str) {
        grant
            .created_threads
            .entry(ProjectId::new(project))
            .or_default()
            .insert(ThreadId::new(thread));
    }

    /// T3's update of an active `thread` in `project`.
    fn updated(thread: &str, project: &str) -> serde_json::Value {
        serde_json::json!({"kind": "thread.updated", "sequence": 11, "location": "active",
            "thread": fixtures::thread_shell(thread, project, None)})
    }

    fn delete(world: &mut World, thread: &str) {
        let removed = serde_json::json!({"kind": "thread.removed", "sequence": 12,
            "location": "active", "threadId": thread});
        world.apply_shell_item(&removed).unwrap();
        world
            .forget_deleted(&[ThreadId::new(thread)], &serde_json::json!({}))
            .unwrap();
    }

    #[test]
    fn whole_project_share_shows_its_threads_and_nested_ones() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        for visible in [
            "t-shared",
            "t-sub",
            "t-other-chat",
            "t-side",
            "t-archived",
            "t-ro",
        ] {
            assert!(policy.thread(visible).is_some(), "{visible}");
        }
        for hidden in ["t-hidden", "t-hidden-sub", "t-unknown"] {
            assert!(policy.thread(hidden).is_none(), "{hidden}");
        }
        assert_eq!(
            policy.thread("t-ro").unwrap().chat.access.preset,
            Preset::ReadOnly
        );
    }

    #[test]
    fn selected_scope_limits_to_chosen_threads_and_their_subagents() {
        let grant = grant_with([("p-shared", project(Preset::Reply, selected(["t-shared"])))]);
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert!(policy.thread("t-shared").is_some());
        assert!(policy.thread("t-sub").is_some());
        assert!(policy.thread("t-other-chat").is_none());
        assert!(
            policy.thread("t-side").is_none(),
            "side chat of an unselected chat"
        );
        assert!(policy.thread("t-archived").is_none());
    }

    #[test]
    fn subagent_of_unshared_thread_stays_hidden_even_if_project_shared_elsewhere() {
        let grant = grant_with([("p-other", project(Preset::Reply, selected(["t-nothing"])))]);
        let world = fixtures::world();
        assert!(Policy::new(&grant, &world).thread("t-hidden-sub").is_none());
    }

    #[test]
    fn paused_hides_everything() {
        let mut grant = fixtures::grant();
        grant.paused = true;
        add_created(&mut grant, "p-shared", "t-new");
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert!(policy.thread("t-shared").is_none());
        assert!(policy.thread("t-new").is_none());
        assert!(policy.project("p-shared").is_none());
    }

    #[test]
    fn created_threads_are_visible_only_while_the_mirror_has_them() {
        let mut grant = grant_with([("p-shared", project(Preset::ReplyAndNewChats, selected([])))]);
        add_created(&mut grant, "p-shared", "t-other-chat");
        add_created(&mut grant, "p-shared", "t-brand-new");
        let mut world = fixtures::world();
        let attachment = "t-brand-new-0123abcd-0123-4567-89ab-0123456789ab";
        let hidden = |world: &World| {
            let policy = Policy::new(&grant, world);
            policy.thread("t-brand-new").is_none()
                && policy.thread_cwd("t-brand-new").is_none()
                && !policy.attachment_allowed(attachment)
        };
        assert!(hidden(&world), "not mirrored yet");

        world
            .apply_shell_item(&updated("t-brand-new", "p-shared"))
            .unwrap();
        let policy = Policy::new(&grant, &world);
        assert!(policy.thread("t-other-chat").is_some());
        assert_eq!(
            policy.thread("t-brand-new").unwrap().project_id.as_str(),
            "p-shared"
        );
        assert!(policy.attachment_allowed(attachment));
        assert!(policy.thread("t-shared").is_none());

        let mut deleted = world.clone();
        delete(&mut deleted, "t-brand-new");
        assert!(hidden(&deleted));

        // Moved out of the share, then deleted: the project it started in does not bring it back.
        world
            .apply_shell_item(&updated("t-brand-new", "p-other"))
            .unwrap();
        assert!(hidden(&world));
        delete(&mut world, "t-brand-new");
        assert!(world.thread("t-brand-new").is_none() && hidden(&world));
    }

    #[test]
    fn created_threads_count_only_while_their_project_is_shared() {
        let mut grant = grant_with([("p-ro", project(Preset::Reply, selected([])))]);
        add_created(&mut grant, "p-shared", "t-shared");
        add_created(&mut grant, "p-shared", "t-brand-new");
        let mut world = fixtures::world();
        world
            .apply_shell_item(&updated("t-brand-new", "p-shared"))
            .unwrap();
        let policy = Policy::new(&grant, &world);
        assert!(policy.thread("t-shared").is_none());
        assert!(policy.thread("t-brand-new").is_none());
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert!(!policy.attachment_allowed(&format!("t-brand-new-{uuid}")));
    }

    #[test]
    fn a_thread_whose_mirror_project_differs_from_the_grant_entry_is_judged_by_the_mirror() {
        // The friend "created" an id that turns out to be a hidden thread of another project.
        let mut grant = fixtures::grant();
        add_created(&mut grant, "p-shared", "t-hidden");
        let world = fixtures::world();
        assert!(Policy::new(&grant, &world).thread("t-hidden").is_none());
    }

    #[test]
    fn lineage_cycles_terminate() {
        let grant = grant_with([(
            "p",
            project(Preset::Reply, ChatScope::Selected(Default::default())),
        )]);
        let mut world = World::default();
        let a = serde_json::json!({"kind": "thread.updated", "sequence": 1, "location": "active",
            "thread": fixtures::thread_shell("a", "p", Some(("b", "subagent")))});
        let b = serde_json::json!({"kind": "thread.updated", "sequence": 2, "location": "active",
            "thread": fixtures::thread_shell("b", "p", Some(("a", "subagent")))});
        world.apply_shell_item(&a).unwrap();
        world.apply_shell_item(&b).unwrap();
        assert!(Policy::new(&grant, &world).thread("a").is_none());
    }

    #[test]
    fn attachment_segments_match_t3() {
        assert_eq!(
            thread_attachment_segment("Thread One!").as_deref(),
            Some("thread-one")
        );
        assert_eq!(
            thread_attachment_segment("--a__b--").as_deref(),
            Some("a__b")
        );
        assert_eq!(
            thread_attachment_segment("pending").as_deref(),
            Some("_pending")
        );
        assert_eq!(thread_attachment_segment("!!!"), None);
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert_eq!(
            attachment_thread_segment(&format!("t-shared-{uuid}")).as_deref(),
            Some("t-shared")
        );
        assert_eq!(
            attachment_thread_segment(&format!("t-shared-{uuid}-png")).as_deref(),
            Some("t-shared")
        );
        assert_eq!(
            attachment_thread_segment(&format!("pending-{uuid}")).as_deref(),
            Some("pending")
        );
        assert_eq!(attachment_thread_segment("t-shared-notauuid"), None);
        assert_eq!(attachment_thread_segment(&format!("../t-{uuid}")), None);
        assert_eq!(attachment_thread_segment(&format!("-{uuid}")), None);
    }

    #[test]
    fn attachments_of_hidden_threads_are_refused() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert!(policy.attachment_allowed(&format!("t-shared-{uuid}")));
        assert!(policy.attachment_allowed(&format!("pending-{uuid}-jpg")));
        assert!(!policy.attachment_allowed(&format!("t-hidden-{uuid}")));
        assert!(!policy.attachment_allowed("garbage"));
    }

    #[test]
    fn attachments_whose_slug_a_hidden_thread_shares_are_refused() {
        let grant = fixtures::grant();
        let mut world = fixtures::world();
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert!(Policy::new(&grant, &world).attachment_allowed(&format!("t-shared-{uuid}")));
        // `T.Shared` slugs to `t-shared` as well; its attachments would pass for the shared one's.
        world
            .apply_shell_item(
                &serde_json::json!({"kind": "thread.updated", "sequence": 11, "location": "active",
                "thread": fixtures::thread_shell("T.Shared", "p-other", None)}),
            )
            .unwrap();
        assert!(!Policy::new(&grant, &world).attachment_allowed(&format!("t-shared-{uuid}")));
    }

    #[test]
    fn a_capability_that_bypasses_the_agent_is_held_only_where_the_cap_is() {
        let full = || with_access(everything(), ChatScope::All);
        let mut grant = grant_with([("p-shared", full()), ("p-ro", full())]);
        cap(&mut grant, "p-shared");
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert_eq!(
            policy.require("p-shared", Cap::Files),
            Err(Denial::held_by_approval(Cap::Files))
        );
        assert_eq!(policy.require("p-ro", Cap::Files), Ok(()));
        assert_eq!(policy.require("p-shared", Cap::Organize), Ok(()));
        let reply = grant_with([("p-shared", project(Preset::Reply, ChatScope::All))]);
        assert_eq!(
            Policy::new(&reply, &world).require("p-shared", Cap::Files),
            Err(Denial::capability(Cap::Files))
        );
        assert!(policy.thread("t-shared").unwrap().chat.requires_approval);
        assert!(!policy.thread("t-ro").unwrap().chat.requires_approval);
        assert!(
            policy.thread_requires_approval("t-hidden"),
            "unseen counts as held"
        );
    }

    /// Read-only with tidying, on `chats`.
    fn tidy(chats: ChatScope) -> ProjectGrant {
        let access = ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..ProjectAccess::default()
        };
        with_access(access, chats)
    }

    /// Whether `require` agrees with the chats: Organize on every chat of `p-shared` seen.
    fn organizes_every_chat(grant: &Grant, world: &World) -> bool {
        let policy = Policy::new(grant, world);
        let every = ["t-shared", "t-sub", "t-other-chat", "t-side", "t-archived"]
            .into_iter()
            .filter_map(|id| policy.thread(id))
            .all(|thread| thread.chat.access.stores(Cap::Organize));
        let required = policy.require("p-shared", Cap::Organize).is_ok();
        assert_eq!(required, every, "project-wide agrees with per-chat");
        required
    }

    #[test]
    fn a_chats_capability_is_the_projects_where_every_chat_seen_gets_it() {
        let world = fixtures::world();
        let join = |a: ProjectGrant, b: ProjectGrant| {
            grant_with([("p-shared", a)]).join(grant_with([("p-shared", b)]))
        };
        let read_only = |chats| project(Preset::ReadOnly, chats);
        // A chat only the untidy source shows is not tidied.
        let grant = join(read_only(ChatScope::All), tidy(selected(["t-shared"])));
        assert!(!organizes_every_chat(&grant, &world));
        let grant = join(
            read_only(selected(["t-shared"])),
            tidy(selected(["t-shared"])),
        );
        assert!(organizes_every_chat(&grant, &world));
        let grant = join(read_only(ChatScope::All), tidy(ChatScope::All));
        assert!(organizes_every_chat(&grant, &world));
        // No chat seen, none a source tidies: not even one the friend starts.
        let grant = grant_with([("p-shared", read_only(selected([])))]);
        assert_eq!(
            Policy::new(&grant, &world).require("p-shared", Cap::Organize),
            Err(Denial::capability(Cap::Organize))
        );
    }

    #[test]
    fn a_chat_the_friend_started_counts_with_what_every_source_gives_it() {
        let world = fixtures::world();
        // Untidy, showing no chat: their own chat is seen, untidied.
        let mut grant = grant_with([("p-shared", project(Preset::ReplyAndNewChats, selected([])))]);
        add_created(&mut grant, "p-shared", "t-other-chat");
        assert!(!organizes_every_chat(&grant, &world));
        // Tidying `t-shared`, an untidy source showing `t-other-chat`: untidied, unless the
        // friend started it, which the tidying source shows too.
        let mut grant =
            grant_with([("p-shared", tidy(selected(["t-shared"])))]).join(grant_with([(
                "p-shared",
                project(Preset::ReadOnly, selected(["t-other-chat"])),
            )]));
        assert!(!organizes_every_chat(&grant, &world));
        add_created(&mut grant, "p-shared", "t-other-chat");
        assert!(organizes_every_chat(&grant, &world));
        assert!(
            Policy::new(&grant, &world).thread("t-side").is_some(),
            "nested in it, so counted"
        );
    }

    #[test]
    fn a_project_shared_only_through_everything_is_shared_like_a_listed_one() {
        let grant = Grant {
            all_projects: Some(with_access(everything(), ChatScope::All)),
            ..grant_with([("p-ro", project(Preset::ReadOnly, ChatScope::All))])
        };
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert_eq!(policy.require("p-other", Cap::GitPush), Ok(()));
        assert_eq!(
            policy.require("p-ro", Cap::Organize),
            Err(Denial::capability(Cap::Organize)),
            "listed: its own entry decides"
        );
        assert_eq!(
            policy.require("p-gone", Cap::Organize),
            Err(Denial::not_shared()),
            "only projects the host has"
        );
        assert!(policy.thread("t-hidden-sub").is_some());
        let shared: Vec<_> = policy.shared_projects().map(|p| p.id.as_str()).collect();
        assert_eq!(shared, ["p-other", "p-ro", "p-shared"]);
    }

    #[test]
    fn threads_started_in_a_project_shared_only_through_everything_are_theirs() {
        let mut grant = Grant {
            all_projects: Some(project(Preset::ReplyAndNewChats, ChatScope::All)),
            ..Grant::default()
        };
        add_created(&mut grant, "p-other", "t-brand-new");
        let mut world = fixtures::world();
        world
            .apply_shell_item(&updated("t-brand-new", "p-other"))
            .unwrap();
        let policy = Policy::new(&grant, &world);
        assert_eq!(
            policy.thread("t-brand-new").unwrap().project_id.as_str(),
            "p-other"
        );
        let uuid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert!(policy.attachment_allowed(&format!("t-brand-new-{uuid}")));
    }
}
