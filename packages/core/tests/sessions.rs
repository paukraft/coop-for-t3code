//! The node's session API between real nodes: what it accepts, and that sessions
//! are memory-only live. Joining by a session's code is in `session_codes.rs`.

mod common;

use std::collections::BTreeSet;

use common::{befriend, eventually, invited, join, node, restart};
use coop_core::store::{Share, SharePolicy};
use coop_core::wire::control::SessionInfo;
use coop_core::{EndpointId, Node, NodeEvent, SecretKey, SessionError};
use tokio::sync::broadcast;

/// Why `result` failed, as the node's typed refusal.
fn refusal<T: std::fmt::Debug>(result: anyhow::Result<T>) -> SessionError {
    result.unwrap_err().downcast().unwrap()
}

/// The ports `node` is offered by `friend`.
fn offered(node: &Node, friend: &EndpointId) -> Vec<u16> {
    let remote = node.friend(friend).and_then(|friend| friend.remote);
    remote
        .map(|remote| remote.ports.iter().map(|shared| shared.port).collect())
        .unwrap_or_default()
}

/// The sessions `friend` tells `node` it is a member of.
fn their_sessions(node: &Node, friend: &EndpointId) -> Vec<SessionInfo> {
    let remote = node.friend(friend).and_then(|friend| friend.remote);
    remote.map(|remote| remote.sessions).unwrap_or_default()
}

/// `host`'s session `id` as its members are told of it.
fn as_told(host: &Node, id: &str) -> SessionInfo {
    let session = host.sessions().into_iter().find(|s| s.id == id).unwrap();
    SessionInfo {
        id: session.id,
        name: session.name,
        live: session.live_since.is_some(),
        live_since: session.live_since,
    }
}

fn ports(ports: impl IntoIterator<Item = u16>) -> Share {
    Share {
        extra_ports: ports.into_iter().collect(),
        ..Share::default()
    }
}

#[tokio::test]
async fn a_restart_ends_every_session_and_keeps_it_to_start_again() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    pau.set_share_policy(
        &max.id(),
        SharePolicy {
            share: ports([7000]),
            ..SharePolicy::default()
        },
    )
    .unwrap();
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), true)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    eventually("the session's port offered", || {
        offered(&max, &pau.id()) == [7000, 7777]
    })
    .await;

    let pau = restart(&max, pau).await;
    let sessions = pau.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        (sessions[0].id.as_str(), sessions[0].live_since),
        (jam.as_str(), None)
    );
    assert_eq!(sessions[0].friends, BTreeSet::from([max.id()]));
    eventually("only the forever share offered", || {
        offered(&max, &pau.id()) == [7000]
    })
    .await;

    pau.start_session(&jam).unwrap();
    let session = pau.sessions().remove(0);
    assert!(
        session.friends.is_empty() && session.invited == BTreeSet::from([max.id()]),
        "the last run's members are asked again"
    );
    eventually("Max is invited again", || {
        invited(&max, &pau.id()) == [jam.clone()]
    })
    .await;
    assert_eq!(offered(&max, &pau.id()), [7000], "nothing until he joins");
    max.accept_session_invite(&pau.id(), &jam).unwrap();
    eventually("started again", || offered(&max, &pau.id()) == [7000, 7777]).await;
}

#[tokio::test]
async fn whoever_joined_while_it_was_ended_is_in_when_it_starts() {
    let (pau, max, ada) = (node("Pau").await, node("Max").await, node("Ada").await);
    befriend(&pau, &max).await;
    befriend(&pau, &ada).await;
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), true)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    join(&pau, &ada, &jam).await;
    pau.stop_session(&jam).unwrap();
    let ended = pau.sessions().remove(0);
    assert_eq!(
        (ended.friends.len(), ended.ready.len()),
        (2, 0),
        "stopping keeps who was in"
    );

    // Ada says yes to the next run; Max says nothing.
    pau.remove_from_session(&jam, &ada.id()).unwrap();
    join(&pau, &ada, &jam).await;
    assert_eq!(pau.sessions()[0].ready, BTreeSet::from([ada.id()]));
    pau.start_session(&jam).unwrap();
    let live = pau.sessions().remove(0);
    assert_eq!(live.friends, BTreeSet::from([ada.id()]));
    assert_eq!(live.invited, BTreeSet::from([max.id()]));
    assert!(live.ready.is_empty());
    eventually("Ada in at once", || offered(&ada, &pau.id()) == [7777]).await;
    assert!(offered(&max, &pau.id()).is_empty());
}

#[tokio::test]
async fn leaving_takes_me_out_at_once() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), true)
        .await
        .unwrap();
    assert_eq!(
        refusal(max.leave_session(&pau.id(), &jam)),
        SessionError::Unknown(jam.clone()),
        "not in it"
    );
    join(&pau, &max, &jam).await;
    eventually("shared", || offered(&max, &pau.id()) == [7777]).await;

    max.leave_session(&pau.id(), &jam).unwrap();
    eventually("out", || {
        let session = pau.sessions().remove(0);
        session.friends.is_empty() && session.invited.is_empty()
    })
    .await;
    eventually("access gone", || offered(&max, &pau.id()).is_empty()).await;
    eventually("no longer told", || {
        their_sessions(&max, &pau.id()).is_empty()
    })
    .await;
}

#[tokio::test]
async fn sessions_are_checked_ordered_and_edited_live() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let stranger = SecretKey::generate().public();
    let members = BTreeSet::from([max.id()]);
    let create = async |name: &str, invite: &BTreeSet<EndpointId>| {
        pau.create_session(name, invite.clone(), Share::default(), false)
            .await
    };
    assert_eq!(
        refusal(create("   ", &members).await),
        SessionError::BadName
    );
    assert_eq!(
        refusal(create(&"x".repeat(65), &members).await),
        SessionError::BadName
    );
    assert_eq!(
        refusal(create("Jam", &BTreeSet::from([max.id(), stranger])).await),
        SessionError::NotAFriend(stranger)
    );
    assert!(pau.sessions().is_empty(), "nothing stored by a refusal");
    for unknown in [
        pau.start_session("nope"),
        pau.stop_session("nope"),
        pau.delete_session("nope"),
        pau.update_session("nope", "Jam", Share::default()),
        pau.invite_to_session("nope", &max.id()),
        pau.remove_from_session("nope", &max.id()),
    ] {
        assert_eq!(refusal(unknown), SessionError::Unknown("nope".into()));
    }

    let b = create(&format!("  {}  ", "b".repeat(64)), &members)
        .await
        .unwrap();
    let a = create("a", &members).await.unwrap();
    let live = create("z", &members).await.unwrap();
    pau.start_session(&live).unwrap();
    let names: Vec<_> = pau.sessions().into_iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        ["z", "a", &"b".repeat(64)],
        "live first, then by name"
    );

    pau.update_session(&live, "z", ports([8080])).unwrap();
    assert!(
        offered(&max, &pau.id()).is_empty(),
        "invited, not a member: nothing shared"
    );
    join(&pau, &max, &live).await;
    eventually("a member now", || offered(&max, &pau.id()) == [8080]).await;
    pau.update_session(&live, "z", ports([9090])).unwrap();
    eventually("the edit applies live", || {
        offered(&max, &pau.id()) == [9090]
    })
    .await;
    pau.remove_from_session(&live, &max.id()).unwrap();
    eventually("no longer a member", || offered(&max, &pau.id()).is_empty()).await;
    assert_eq!(
        refusal(pau.invite_to_session(&live, &stranger)),
        SessionError::NotAFriend(stranger)
    );
    pau.delete_session(&a).unwrap();
    pau.delete_session(&b).unwrap();
    let left: Vec<_> = pau.sessions().into_iter().map(|s| s.id).collect();
    assert_eq!(left, [live]);
}

#[tokio::test]
async fn members_see_the_hosts_sessions_and_whether_they_are_live() {
    let (pau, max, ada) = (node("Pau").await, node("Max").await, node("Ada").await);
    befriend(&pau, &max).await;
    befriend(&pau, &ada).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    let solo = pau
        .create_session("Solo", [].into(), Share::default(), false)
        .await
        .unwrap();
    join(&pau, &ada, &solo).await;
    let info = |id: &str, name: &str, live| {
        let told = as_told(&pau, id);
        assert_eq!((told.name.as_str(), told.live), (name, live));
        told
    };
    eventually("Max sees Jam live", || {
        their_sessions(&max, &pau.id()) == [info(&jam, "Jam", true)]
    })
    .await;
    eventually("Ada sees Solo ended", || {
        their_sessions(&ada, &pau.id()) == [info(&solo, "Solo", false)]
    })
    .await;

    pau.stop_session(&jam).unwrap();
    pau.remove_from_session(&solo, &ada.id()).unwrap();
    join(&pau, &max, &solo).await;
    eventually("Max sees both, by name, as they are", || {
        their_sessions(&max, &pau.id()) == [info(&jam, "Jam", false), info(&solo, "Solo", false)]
    })
    .await;
    eventually("Ada is in none", || {
        their_sessions(&ada, &pau.id()).is_empty()
    })
    .await;
}

#[tokio::test]
async fn an_invite_gives_nothing_until_taken_and_goes_when_answered_or_withdrawn() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let mut events = max.events();
    let jam = pau
        .create_session("Jam", [max.id()].into(), ports([7777]), true)
        .await
        .unwrap();
    let info = as_told(&pau, &jam);
    assert!(info.live && info.live_since.is_some());
    let state = |node: &Node| {
        let session = node.sessions().remove(0);
        (session.friends, session.invited)
    };
    let none = BTreeSet::new;
    let only_max = || BTreeSet::from([max.id()]);
    assert_eq!(state(&pau), (none(), only_max()));
    eventually("Max is told", || {
        max.friend(&pau.id())
            .and_then(|pau| pau.remote)
            .is_some_and(|remote| remote.invites == [info.clone()])
    })
    .await;
    assert!(offered(&max, &pau.id()).is_empty(), "nothing shared yet");
    let invited_events = |events: &mut broadcast::Receiver<NodeEvent>| {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, NodeEvent::Invited { .. }))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        invited_events(&mut events),
        [NodeEvent::Invited {
            friend: pau.id(),
            session: info.clone(),
        }],
        "announced once"
    );
    assert!(their_sessions(&max, &pau.id()).is_empty(), "not a member");

    // Declined: gone on both sides.
    max.decline_session_invite(&pau.id(), &jam).unwrap();
    eventually("the invite goes", || state(&pau) == (none(), none())).await;
    eventually("Max no longer sees it", || {
        invited(&max, &pau.id()).is_empty()
    })
    .await;
    assert_eq!(
        refusal(max.accept_session_invite(&pau.id(), &jam)),
        SessionError::Unknown(jam.clone()),
        "no invite to take"
    );

    // Withdrawn by the host.
    pau.invite_to_session(&jam, &max.id()).unwrap();
    eventually("invited again", || {
        invited(&max, &pau.id()) == [jam.clone()]
    })
    .await;
    pau.remove_from_session(&jam, &max.id()).unwrap();
    eventually("withdrawn", || invited(&max, &pau.id()).is_empty()).await;
    assert!(
        invited_events(&mut events).is_empty(),
        "inviting again soon after is not announced again"
    );

    // Taken: a member, shared with at once.
    join(&pau, &max, &jam).await;
    assert_eq!(state(&pau), (only_max(), none()));
    eventually("shared", || offered(&max, &pau.id()) == [7777]).await;
    assert_eq!(their_sessions(&max, &pau.id()), [info]);
    pau.invite_to_session(&jam, &max.id()).unwrap();
    assert_eq!(state(&pau), (only_max(), none()), "a member is not invited");
    assert!(pau.knocks().is_empty(), "nothing was asked");
}

#[tokio::test]
async fn an_ended_session_taken_makes_a_member_and_starts_nothing() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), false)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    assert_eq!(pau.sessions()[0].live_since, None);
    assert!(offered(&max, &pau.id()).is_empty());
}

#[tokio::test]
async fn removing_a_friend_or_deleting_the_session_drops_its_invites() {
    let (pau, max, ada) = (node("Pau").await, node("Max").await, node("Ada").await);
    befriend(&pau, &max).await;
    befriend(&pau, &ada).await;
    let jam = pau
        .create_session("Jam", [max.id(), ada.id()].into(), Share::default(), false)
        .await
        .unwrap();
    eventually("Ada is told", || invited(&ada, &pau.id()) == [jam.clone()]).await;

    pau.remove_friend(&max.id()).unwrap();
    assert_eq!(pau.sessions()[0].invited, BTreeSet::from([ada.id()]));
    pau.delete_session(&jam).unwrap();
    eventually("Ada's invite goes", || invited(&ada, &pau.id()).is_empty()).await;
}
