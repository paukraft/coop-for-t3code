mod common;

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use common::{befriend, befriend_by, eventually, introduce, node, wait_online};
use coop_core::store::Friend;
use coop_core::transport::PathKind;
use coop_core::wire::pair::{INVITE_VERSION, Invite, Nonce};
use coop_core::wire::{CONTROL_ALPN, PAIR_ALPN, T3_ALPN, TUNNEL_ALPN};
use coop_core::{JoinStatus, Node, NodeEvent, RedeemError, SessionError};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};

#[tokio::test]
async fn pairs_both_ways_and_comes_online() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;

    let max_seen_by_pau = pau.friend(&max.id()).unwrap();
    assert_eq!(max_seen_by_pau.name, "Max");
    let pau_seen_by_max = max.friend(&pau.id()).unwrap();
    assert_eq!(pau_seen_by_max.name, "Pau");
    let path = pau_seen_by_max.path.expect("online friends have a path");
    assert_eq!(path.kind, PathKind::Direct);
    let invites = pau.invites();
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0].invite.redeemed_by, Some(max.id()), "used by Max");

    let remote = pau_seen_by_max.remote.unwrap();
    assert_eq!(remote.name, "Pau");
    assert_eq!(remote.app_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        remote.scopes,
        ["orchestration:read"],
        "TestHost's base grant"
    );

    // Both sides persisted the friendship.
    assert!(pau.store().read(|s| s.is_friend(&max.id())));
    assert!(max.store().read(|s| s.is_friend(&pau.id())));
}

async fn ended_as(asker: &Node, status: JoinStatus) {
    eventually(&format!("the request {status:?}"), || {
        asker.joining().is_some_and(|asked| asked.status == status)
    })
    .await;
}

fn code_gone<T: std::fmt::Debug>(result: anyhow::Result<T>) -> bool {
    let error = result.unwrap_err();
    matches!(error.downcast_ref(), Some(RedeemError::CodeGone))
}

fn friends(a: &Node, b: &Node) -> bool {
    a.store().read(|s| s.is_friend(&b.id()))
}

#[tokio::test]
async fn a_friend_request_waits_for_the_host() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    let mut events = pau.events();
    let asked = max.enter_code(&invite.code).await.unwrap();
    assert_eq!(
        (asked.status, asked.session_name, asked.friend),
        (JoinStatus::Waiting, None, None)
    );
    let knock = pau.knocks().remove(0);
    assert_eq!(
        (knock.friend, knock.session.as_deref(), knock.name.as_str()),
        (None, None, "Max")
    );
    assert!(knock.check.is_some());
    assert_eq!(knock.check, asked.check, "both see it");
    let heard = std::iter::from_fn(|| events.try_recv().ok());
    assert!(
        heard
            .into_iter()
            .any(|e| e == NodeEvent::Knocked(knock.clone()))
    );
    assert!(!friends(&pau, &max) && !friends(&max, &pau), "only asked");
    assert_eq!(pau.invites()[0].invite.redeemed_by, None);

    pau.accept_knock(&knock.id).unwrap();
    ended_as(&max, JoinStatus::Accepted).await;
    assert_eq!(max.joining().unwrap().friend, Some(pau.id()));
    wait_online(&pau, &max).await;
    assert!(pau.knocks().is_empty());
    assert_eq!(pau.invites()[0].invite.redeemed_by, Some(max.id()));
}

/// A declined or withdrawn request leaves the invite to whoever it is for.
#[tokio::test]
async fn declining_or_cancelling_leaves_the_invite_open() {
    let (pau, eve, max) = (node("Pau").await, node("Eve").await, node("Max").await);
    introduce(&pau, &eve);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    eve.enter_code(&invite.code).await.unwrap();
    assert!(pau.dismiss_knock(&pau.knocks()[0].id));
    ended_as(&eve, JoinStatus::Declined).await;
    assert!(!friends(&pau, &eve) && !friends(&eve, &pau));

    max.enter_code(&invite.code).await.unwrap();
    let withdrawn = pau.knocks().remove(0);
    assert!(max.cancel_join());
    eventually("withdrawn", || pau.knocks().is_empty()).await;
    let error = pau.accept_knock(&withdrawn.id).unwrap_err();
    assert_eq!(
        error.downcast::<SessionError>().unwrap(),
        SessionError::NoSuchKnock(withdrawn.id)
    );
    assert!(!friends(&pau, &max));
    befriend_by(&pau, &max, &invite.code).await;
}

#[tokio::test]
async fn accepting_one_uses_the_invite_up() {
    let (pau, max, lisa) = (node("Pau").await, node("Max").await, node("Lisa").await);
    introduce(&pau, &max);
    introduce(&pau, &lisa);
    let invite = pau.create_invite().await.unwrap();
    lisa.enter_code(&invite.code).await.unwrap();
    befriend_by(&pau, &max, &invite.code).await;
    ended_as(&lisa, JoinStatus::Declined).await;
    assert!(pau.knocks().is_empty());
    assert!(code_gone(lisa.enter_code(&invite.code).await));
    // While another invite is open: refused for its secret, not at the handshake.
    let _other = pau.create_invite().await.unwrap();
    assert!(code_gone(lisa.enter_code(&invite.code).await));
    assert!(!friends(&pau, &lisa) && lisa.friends().is_empty());
}

/// If the host's answer is lost, whoever was accepted asks again and is in at once.
#[tokio::test]
async fn a_friend_who_asks_again_is_in_at_once() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    // Accepted, but the answer never arrived: Max has no record of Pau.
    pau.store()
        .update(|s| {
            s.invites[0].redeemed_by = Some(max.id());
            s.friends.insert(max.id(), Friend::default());
        })
        .unwrap();
    let asked = max.enter_code(&invite.code).await.unwrap();
    assert_eq!(asked.status, JoinStatus::Accepted);
    assert!(friends(&max, &pau) && pau.knocks().is_empty());

    // By an open invite too, which stays open: nobody new was accepted.
    let open = pau.create_invite().await.unwrap();
    let asked = max.enter_code(&open.code).await.unwrap();
    assert_eq!(asked.status, JoinStatus::Accepted);
    let invites = pau.invites();
    let open = invites.iter().find(|i| i.invite.id == open.id).unwrap();
    assert_eq!(open.invite.redeemed_by, None);
}

/// Who removed me asks like anyone new, and is the same friend again once accepted.
#[tokio::test]
async fn a_friend_who_removed_me_asks_again() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    max.remove_friend(&pau.id()).unwrap();
    eventually("Pau hears", || !friends(&pau, &max)).await;
    let invite = pau.create_invite().await.unwrap();
    let asked = max.enter_code(&invite.code).await.unwrap();
    assert_eq!(asked.status, JoinStatus::Waiting);
    assert!(asked.check.is_some() && !friends(&pau, &max));
    pau.accept_knock(&pau.knocks()[0].id).unwrap();
    wait_online(&pau, &max).await;
    assert_eq!(pau.friends().len(), 1);
}

#[tokio::test]
async fn expired_cancelled_and_forged_invites_are_refused() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);

    // Gone while someone asks with it: they are declined.
    let expired = pau.create_invite().await.unwrap();
    max.enter_code(&expired.code).await.unwrap();
    let asked = pau.knocks().remove(0);
    pau.store()
        .update(|s| s.invites[0].expires_at = Utc::now() - TimeDelta::seconds(1))
        .unwrap();
    assert!(pau.accept_knock(&asked.id).is_err(), "too late");
    ended_as(&max, JoinStatus::Declined).await;
    assert!(pau.invites().is_empty());
    assert!(code_gone(max.enter_code(&expired.code).await));

    let cancelled = pau.create_invite().await.unwrap();
    max.enter_code(&cancelled.code).await.unwrap();
    assert!(pau.cancel_invite(&cancelled.id).unwrap());
    ended_as(&max, JoinStatus::Declined).await;
    assert!(code_gone(max.enter_code(&cancelled.code).await));

    let open = pau.create_invite().await.unwrap();
    let forged = Invite {
        endpoint_id: pau.id(),
        name: "Pau".into(),
        nonce: Nonce::random(),
        session: String::new(),
        v: INVITE_VERSION,
    };
    assert!(code_gone(max.enter_code(&forged.to_code()).await));
    assert_eq!(pau.invites().len(), 1, "a wrong secret consumes nothing");
    assert!(pau.friends().is_empty() && max.friends().is_empty());
    befriend_by(&pau, &max, &open.code).await;
}

#[tokio::test]
async fn own_invite_is_refused() {
    let pau = node("Pau").await;
    let invite = pau.create_invite().await.unwrap();
    assert!(pau.enter_code(&invite.code).await.is_err());
}

/// A stranger (valid iroh peer, not a friend) gets no connection on any ALPN, and on pair
/// only while an invite is open (or there is a session, `session_codes.rs`).
#[tokio::test]
async fn strangers_are_turned_away_at_the_handshake() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let stranger = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    for alpn in [CONTROL_ALPN, T3_ALPN, TUNNEL_ALPN, PAIR_ALPN] {
        assert!(
            refused(&stranger, pau.addr(), alpn).await,
            "{}",
            String::from_utf8_lossy(alpn)
        );
    }
    let _invite = pau.create_invite().await.unwrap();
    assert!(
        !refused(&stranger, pau.addr(), PAIR_ALPN).await,
        "pair is open with an invite"
    );
    assert!(refused(&stranger, pau.addr(), CONTROL_ALPN).await);
}

/// A friend who removed me keeps their row (shown as such, to befriend again) but reaches me
/// only as a stranger would: nothing of mine is served to them.
#[tokio::test]
async fn a_friend_who_removed_me_is_turned_away_like_a_stranger() {
    let pau = node("Pau").await;
    let key = SecretKey::generate();
    let max = Endpoint::builder(presets::Minimal)
        .secret_key(key.clone())
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let removed_me = |removed_by_peer| {
        pau.store()
            .update(|s| {
                let friend = s.friends.entry(key.public()).or_default();
                friend.removed_by_peer = removed_by_peer;
            })
            .unwrap();
    };
    removed_me(false);
    assert!(
        !refused(&max, pau.addr(), T3_ALPN).await,
        "a friend gets in"
    );

    removed_me(true);
    for alpn in [CONTROL_ALPN, T3_ALPN, TUNNEL_ALPN, PAIR_ALPN] {
        assert!(
            refused(&max, pau.addr(), alpn).await,
            "{}",
            String::from_utf8_lossy(alpn)
        );
    }
    let _invite = pau.create_invite().await.unwrap();
    assert!(
        !refused(&max, pau.addr(), PAIR_ALPN).await,
        "pair is open with an invite, as to anyone"
    );
}

/// Whether `alpn` on `to` refuses `from`: no connection, or one closed right away.
async fn refused(from: &Endpoint, to: EndpointAddr, alpn: &[u8]) -> bool {
    let Ok(conn) = from.connect(to, alpn).await else {
        return true;
    };
    // Accepted connections stay open; rejected ones close within a round trip.
    let closed = tokio::time::timeout(Duration::from_millis(500), conn.closed())
        .await
        .is_ok();
    conn.close(0u32.into(), b"");
    closed
}
