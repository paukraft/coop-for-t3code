//! The one place stored state becomes what a friend may do: their forever share
//! joined with every live session they are a member of, with the chats they started. Everything
//! that enforces or advertises a friend's access reads it here, never a share on its own.
//!
//! A friend who is [`held_off`] (paused by me, or hiding what I share) is still served, as a
//! friend with nothing shared ([`Grant::held_off`]). Their T3 Code then gets an empty
//! environment and drops what it had cached of mine, rather than an unreachable one that keeps
//! showing it.

use std::collections::{BTreeMap, BTreeSet};

use coop_policy::{Grant, ProjectGrant, ProjectId};
use iroh::EndpointId;

use crate::store::{ChatScope, Friend, ProjectAccess, Session, Share, State, ThreadId};

/// Whether `friend` gets nothing shared now: I paused sharing with them, or they hide what I
/// share ([`Friend::hidden_by_peer`]), which counts exactly as a pause.
pub(crate) fn held_off(friend: &Friend) -> bool {
    friend.share.paused || friend.hidden_by_peer
}

/// What `state` grants `id` now: their forever share joined with every live session that has
/// them as a member, each project they started chats in showing those too; nothing while they
/// are [`held_off`]. `None` unless they are a friend ([`State::friend`]: not one who removed me).
pub(crate) fn effective(state: &State, id: EndpointId) -> Option<Grant> {
    let friend = state.friend(&id)?;
    if held_off(friend) {
        return Some(Grant::held_off());
    }
    let mut grant = state
        .sessions
        .values()
        .filter(|session| session.is_live() && session.friends.contains(&id))
        .fold(source(&friend.share.share), |grant, session| {
            grant.join(source(&session.share))
        });
    grant.created_threads = created(friend);
    Some(grant)
}

/// The chats `friend` started, by project: theirs wherever a grant covers that project.
pub(crate) fn created(friend: &Friend) -> BTreeMap<ProjectId, BTreeSet<ThreadId>> {
    friend
        .created_threads
        .iter()
        .map(|(project, threads)| (ProjectId::new(project), threads.clone()))
        .collect()
}

/// The chats each of `session`'s members started, by project, one map per member: only
/// members who are friends ([`State::friend`]) and not [`held_off`], as [`effective`] counts them.
pub(crate) fn members_created(
    state: &State,
    session: &Session,
) -> Vec<BTreeMap<ProjectId, BTreeSet<ThreadId>>> {
    session
        .friends
        .iter()
        .filter_map(|id| state.friend(id))
        .filter(|friend| !held_off(friend))
        .map(created)
        .collect()
}

/// `share` as one source: every project under its approval cap, dev-server switch and
/// excluded ports, every project "all projects" covers with all its chats. Neither paused nor
/// showing chats the friend started: those are the friend's, which [`effective`] sets.
pub(crate) fn source(share: &Share) -> Grant {
    let project = |access: ProjectAccess, chats: ChatScope| {
        let grant = ProjectGrant::new(access, share.require_approval, chats);
        if share.share_dev_servers {
            grant.with_dev_servers(share.excluded_ports.clone())
        } else {
            grant
        }
    };
    Grant {
        projects: share
            .projects
            .iter()
            .map(|(id, p)| (ProjectId::new(id), project(p.access, p.chats.clone())))
            .collect(),
        all_projects: share
            .all_projects
            .map(|access| project(access, ChatScope::All)),
        terminal: share.terminal,
        shared_ports: share.extra_ports.clone(),
        ..Grant::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{GitAccess, Preset, ProjectShare, Session, SharePolicy, TerminalAccess};
    use chrono::Utc;
    use coop_policy::Cap;
    use coop_policy::test_support::{everything, preset};
    use iroh::SecretKey;

    fn listing<const N: usize>(projects: [(&str, ProjectAccess); N]) -> Share {
        Share {
            projects: projects
                .into_iter()
                .map(|(id, access)| {
                    let share = ProjectShare {
                        access,
                        chats: ChatScope::All,
                    };
                    (id.to_owned(), share)
                })
                .collect(),
            ..Share::default()
        }
    }

    fn session(friends: &[EndpointId], share: Share, live: bool) -> Session {
        Session {
            name: "Jam".into(),
            created_at: Utc::now(),
            friends: friends.iter().copied().collect(),
            share,
            live_since: live.then(Utc::now),
            ..Session::default()
        }
    }

    /// `max` with `forever`, and `sessions`.
    fn state(max: EndpointId, forever: Share, sessions: Vec<Session>) -> State {
        let mut friend = Friend::new("Max".into(), Utc::now());
        friend.share.share = forever;
        State {
            friends: BTreeMap::from([(max, friend)]),
            sessions: sessions
                .into_iter()
                .enumerate()
                .map(|(i, session)| (format!("s{i}"), session))
                .collect(),
            ..State::default()
        }
    }

    #[test]
    fn a_source_maps_every_field() {
        let share = Share {
            projects: BTreeMap::from([(
                "p".to_owned(),
                ProjectShare {
                    access: everything(),
                    chats: ChatScope::Selected(BTreeSet::from([ThreadId::new("t")])),
                },
            )]),
            all_projects: Some(preset(Preset::Reply)),
            require_approval: true,
            terminal: TerminalAccess::View,
            share_dev_servers: true,
            extra_ports: BTreeSet::from([9000]),
            excluded_ports: BTreeSet::from([5173]),
        };
        let grant = source(&share);
        assert!(!grant.paused);
        assert_eq!(grant.terminal, TerminalAccess::View);
        assert_eq!(grant.shared_ports, BTreeSet::from([9000]));
        let project = &grant.projects["p"];
        assert!(project.new_chat().requires_approval && project.shares_dev_servers());
        assert!(grant.serves("p", 3000, &[vec!["t"]]) && !grant.serves("p", 5173, &[]));
        assert!(
            !grant.serves("p", 3000, &[vec!["u"]]),
            "a chat it does not show"
        );
        assert!(project.chat(&["t"]).is_some() && project.chat(&["u"]).is_none());
        assert!(!project.shows_every_chat());
        // In force: the approval cap holds off what bypasses the agent.
        assert_eq!(
            project.most(),
            ProjectAccess {
                files: false,
                git: GitAccess::Off,
                ..everything()
            }
        );
        assert!(grant.allows("p", Cap::Organize) && !grant.allows("p", Cap::Files));
        let later = grant.project("later").unwrap();
        assert_eq!(later.most(), preset(Preset::Reply));
        assert!(later.new_chat().requires_approval && later.shares_dev_servers());
        assert!(later.shows_every_chat(), "every chat of every project");

        let uncapped = source(&Share {
            require_approval: false,
            ..share
        });
        assert_eq!(uncapped.projects["p"].most(), everything());
        assert!(!uncapped.projects["p"].new_chat().requires_approval);
    }

    #[test]
    fn nothing_shared_grants_nothing() {
        assert_eq!(source(&Share::default()), Grant::default());
        let max = SecretKey::generate().public();
        assert_eq!(
            effective(&state(max, Share::default(), vec![]), max),
            Some(Grant::default())
        );
        let stranger = SecretKey::generate().public();
        let everyone = session(&[max, stranger], listing([("p", everything())]), true);
        let state = state(max, Share::default(), vec![everyone]);
        assert_eq!(effective(&state, stranger), None, "members must be friends");
    }

    #[test]
    fn the_forever_share_joins_every_live_session_of_theirs() {
        let (max, ada) = (
            SecretKey::generate().public(),
            SecretKey::generate().public(),
        );
        let forever = listing([("a", preset(Preset::ReadOnly))]);
        let mut state = state(
            max,
            forever.clone(),
            vec![
                session(&[max], listing([("b", preset(Preset::Reply))]), true),
                session(&[max], listing([("c", everything())]), false),
                session(&[ada], listing([("d", everything())]), true),
                session(
                    &[max, ada],
                    Share {
                        terminal: TerminalAccess::Control,
                        ..listing([("a", preset(Preset::Reply))])
                    },
                    true,
                ),
            ],
        );
        let grant = effective(&state, max).unwrap();
        let ids: Vec<_> = grant.projects.keys().map(ProjectId::as_str).collect();
        assert_eq!(
            ids,
            ["a", "b"],
            "neither an ended session nor someone else's"
        );
        assert_eq!(grant.projects["a"].most(), preset(Preset::Reply));
        assert_eq!(grant.terminal, TerminalAccess::Control);

        for session in state.sessions.values_mut() {
            session.live_since = None;
        }
        assert_eq!(effective(&state, max), Some(source(&forever)));

        state.friends.get_mut(&max).unwrap().share.paused = true;
        state
            .sessions
            .values_mut()
            .for_each(|s| s.live_since = Some(Utc::now()));
        assert_eq!(
            effective(&state, max),
            Some(Grant::held_off()),
            "the pause holds off sessions too"
        );
    }

    #[test]
    fn a_session_free_of_the_cap_does_not_lift_the_forever_shares_cap_elsewhere() {
        let max = SecretKey::generate().public();
        let reply_and_files = ProjectAccess {
            files: true,
            ..preset(Preset::Reply)
        };
        let forever = Share {
            require_approval: true,
            ..listing([("a", reply_and_files)])
        };
        let state = state(
            max,
            forever,
            vec![session(&[max], listing([("b", everything())]), true)],
        );
        let grant = effective(&state, max).unwrap();
        assert!(grant.new_chat_requires_approval("a") && !grant.allows("a", Cap::Files));
        assert!(!grant.new_chat_requires_approval("b") && grant.allows("b", Cap::Files));
    }

    /// "Every chat, read-only" and "chat `x`, reply", one forever and one in a live session,
    /// either way round: they reply in `x` only.
    #[test]
    fn a_chat_gets_only_what_the_shares_showing_it_give() {
        let max = SecretKey::generate().public();
        let every_chat = |level| listing([("p", preset(level))]);
        let chat_x = |level| Share {
            projects: BTreeMap::from([(
                "p".to_owned(),
                ProjectShare {
                    access: preset(level),
                    chats: ChatScope::Selected(BTreeSet::from([ThreadId::new("x")])),
                },
            )]),
            ..Share::default()
        };
        let level = |grant: &Grant, thread| grant.chat("p", &[thread]).map(|c| c.access.preset);
        for (forever, live) in [
            (every_chat(Preset::ReadOnly), chat_x(Preset::Reply)),
            (chat_x(Preset::Reply), every_chat(Preset::ReadOnly)),
        ] {
            let state = state(max, forever, vec![session(&[max], live, true)]);
            let grant = effective(&state, max).unwrap();
            assert_eq!(level(&grant, "x"), Some(Preset::Reply));
            assert_eq!(
                level(&grant, "y"),
                Some(Preset::ReadOnly),
                "not reply everywhere"
            );
        }
    }

    #[test]
    fn chats_they_started_show_wherever_a_share_covers_their_project() {
        let max = SecretKey::generate().public();
        let mut state = state(
            max,
            Share {
                projects: BTreeMap::from([(
                    "a".to_owned(),
                    ProjectShare {
                        access: preset(Preset::Reply),
                        chats: ChatScope::Selected(BTreeSet::new()),
                    },
                )]),
                ..Share::default()
            },
            vec![session(
                &[max],
                Share {
                    all_projects: Some(preset(Preset::ReplyAndNewChats)),
                    ..Share::default()
                },
                true,
            )],
        );
        let threads = |id: &str| BTreeSet::from([ThreadId::new(id)]);
        state.friends.get_mut(&max).unwrap().created_threads = BTreeMap::from([
            ("a".to_owned(), threads("mine-a")),
            ("later".to_owned(), threads("mine-later")),
        ]);
        let grant = effective(&state, max).unwrap();
        assert!(grant.chat("a", &["mine-a"]).is_some());
        assert!(grant.chat("later", &["mine-later"]).is_some());

        state
            .sessions
            .values_mut()
            .for_each(|s| s.live_since = None);
        let grant = effective(&state, max).unwrap();
        assert!(grant.chat("a", &["mine-a"]).is_some());
        assert!(
            grant.chat("later", &["mine-later"]).is_none(),
            "nothing of a project no share covers"
        );
    }

    #[test]
    fn a_friend_is_held_off_while_paused_or_hiding_mine() {
        let max = SecretKey::generate().public();
        let jam = session(&[max], listing([("p", everything())]), true);
        let mut state = state(max, listing([("p", everything())]), vec![jam]);
        state.friends.get_mut(&max).unwrap().created_threads =
            BTreeMap::from([("p".to_owned(), BTreeSet::from([ThreadId::new("mine")]))]);
        let friend = &state.friends[&max];
        assert!(!held_off(friend));
        assert!(
            effective(&state, max)
                .unwrap()
                .chat("p", &["mine"])
                .is_some()
        );

        state.friends.get_mut(&max).unwrap().share = SharePolicy {
            paused: true,
            ..SharePolicy::default()
        };
        assert!(held_off(&state.friends[&max]));
        assert_eq!(effective(&state, max), Some(Grant::held_off()));

        let friend = state.friends.get_mut(&max).unwrap();
        friend.share.paused = false;
        friend.hidden_by_peer = true;
        assert!(held_off(&state.friends[&max]));
        assert_eq!(
            effective(&state, max),
            Some(Grant::held_off()),
            "sessions and their chats too"
        );
        assert_eq!(effective(&state, SecretKey::generate().public()), None);
    }

    #[test]
    fn members_created_gives_each_counted_member_their_own_chats() {
        let (max, ada, bo, cy) = (
            SecretKey::generate().public(),
            SecretKey::generate().public(),
            SecretKey::generate().public(),
            SecretKey::generate().public(),
        );
        let jam = session(&[max, ada, bo, cy], listing([("p", everything())]), true);
        let mut state = state(max, Share::default(), vec![jam.clone()]);
        let mine =
            |id: &str| BTreeMap::from([("p".to_owned(), BTreeSet::from([ThreadId::new(id)]))]);
        for (id, chat) in [(max, "max"), (ada, "ada"), (bo, "bo"), (cy, "cy")] {
            let friend = state
                .friends
                .entry(id)
                .or_insert_with(|| Friend::new(chat.into(), Utc::now()));
            friend.created_threads = mine(chat);
        }
        state.friends.get_mut(&bo).unwrap().removed_by_peer = true;
        state.friends.get_mut(&cy).unwrap().share.paused = true;

        let threads =
            |id: &str| BTreeMap::from([(ProjectId::new("p"), BTreeSet::from([ThreadId::new(id)]))]);
        let mut created = members_created(&state, &jam);
        created.sort();
        let mut expected = vec![threads("max"), threads("ada")];
        expected.sort();
        assert_eq!(
            created, expected,
            "one map each, not a removed or held-off member's"
        );
    }

    #[test]
    fn a_friend_who_removed_me_gets_nothing() {
        let max = SecretKey::generate().public();
        let jam = session(&[max], listing([("p", everything())]), true);
        let mut state = state(max, listing([("p", everything())]), vec![jam]);
        state.friends.get_mut(&max).unwrap().removed_by_peer = true;
        assert_eq!(effective(&state, max), None);
    }
}
