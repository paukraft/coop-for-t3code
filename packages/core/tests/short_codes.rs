//! Short invite codes (`coop/meet/1`) between in-process nodes. Loopback has no discovery, so
//! [`reveal`] tells the invitee where the code's meeting answers, as n0 discovery would.

mod common;

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use common::{befriend_by, eventually, introduce, node};
use coop_core::wire::meet::{MeetRefusal, MeetRequest, MeetResponse, ShortCode};
use coop_core::wire::{MEET_ALPN, read_frame, write_frame};
use coop_core::{CreatedInvite, Node, RedeemError, ShortCodeStatus};
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode, SecretKey};

/// Waits until `inviter`'s short code of `invite` is ready, and lets `invitee` find it.
async fn reveal(inviter: &Node, invitee: &Node, invite: &CreatedInvite) {
    assert_eq!(status(inviter, invite).await, Some(ShortCodeStatus::Ready));
    invitee.add_addr(inviter.short_code_addr(&invite.id).unwrap());
}

/// The short code's status once it left `Starting`; `None` once its invite is gone.
async fn status(inviter: &Node, invite: &CreatedInvite) -> Option<ShortCodeStatus> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status = inviter
            .invites()
            .into_iter()
            .find(|open| open.invite.id == invite.id)
            .and_then(|open| open.short_code)
            .map(|code| code.status);
        if status != Some(ShortCodeStatus::Starting) {
            return status;
        }
        assert!(tokio::time::Instant::now() < deadline, "still starting");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn redeem_error(result: anyhow::Result<impl std::fmt::Debug>) -> RedeemError {
    let error = result.unwrap_err();
    match error.downcast::<RedeemError>() {
        Ok(error) => error,
        Err(other) => panic!("not a redeem error: {other:#}"),
    }
}

#[tokio::test]
async fn a_typed_code_pairs_end_to_end() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    assert_eq!(invite.short_code.len(), 9);
    assert_eq!(
        invite.short_code_expires_at - invite.expires_at,
        TimeDelta::hours(1) - TimeDelta::hours(24)
    );
    reveal(&pau, &max, &invite).await;

    // Read out and typed sloppily.
    let typed = invite.short_code.to_lowercase().replace('-', " ");
    befriend_by(&pau, &max, &format!(" {typed} ")).await;
    assert_eq!(pau.friend(&max.id()).unwrap().name, "Max");
    assert_eq!(max.friend(&pau.id()).unwrap().name, "Pau");
    assert_eq!(
        pau.invites()[0].invite.redeemed_by,
        Some(max.id()),
        "used by Max"
    );
    meeting_ended(&pau, &invite).await;
}

async fn meeting_ended(inviter: &Node, invite: &CreatedInvite) {
    eventually("its meeting ended", || {
        inviter.short_code_addr(&invite.id).is_none()
    })
    .await;
}

#[tokio::test]
async fn the_full_link_works_beside_the_code() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    assert_eq!(status(&pau, &invite).await, Some(ShortCodeStatus::Ready));
    befriend_by(&pau, &max, &invite.code).await;
    meeting_ended(&pau, &invite).await;
}

#[tokio::test]
async fn wrong_used_cancelled_and_expired_codes_lead_nowhere() {
    let (pau, max, lisa) = (node("Pau").await, node("Max").await, node("Lisa").await);
    introduce(&pau, &max);
    introduce(&pau, &lisa);

    let used = pau.create_invite().await.unwrap();
    reveal(&pau, &max, &used).await;
    reveal(&pau, &lisa, &used).await;
    befriend_by(&pau, &max, &used.short_code).await;

    let cancelled = pau.create_invite().await.unwrap();
    reveal(&pau, &lisa, &cancelled).await;
    assert!(pau.cancel_invite(&cancelled.id).unwrap());

    let expired = pau.create_invite().await.unwrap();
    reveal(&pau, &lisa, &expired).await;
    pau.store()
        .update(|s| {
            let invite = s.invites.iter_mut().find(|i| i.id == expired.id).unwrap();
            invite.expires_at = Utc::now() - TimeDelta::seconds(1);
        })
        .unwrap();

    let open = pau.create_invite().await.unwrap();
    reveal(&pau, &lisa, &open).await;
    let mut wrong = ShortCode::random().to_string();
    while wrong == open.short_code {
        wrong = ShortCode::random().to_string();
    }

    // Each looks for its meeting for the whole lookup window, so all at once.
    let (used, cancelled, expired, wrong) = tokio::join!(
        lisa.enter_code(&used.short_code),
        lisa.enter_code(&cancelled.short_code),
        lisa.enter_code(&expired.short_code),
        lisa.enter_code(&wrong),
    );
    for (what, result) in [
        ("used", used),
        ("cancelled", cancelled),
        ("expired", expired),
        ("wrong", wrong),
    ] {
        assert!(
            matches!(redeem_error(result), RedeemError::NoSuchCode),
            "{what}"
        );
    }
    assert!(!pau.store().read(|s| s.is_friend(&lisa.id())));
    // A wrong code costs the open one nothing.
    assert_eq!(status(&pau, &open).await, Some(ShortCodeStatus::Ready));
    befriend_by(&pau, &lisa, &open.short_code).await;
}

/// Whoever is first with the code keeps nobody out: the host picks.
#[tokio::test]
async fn everyone_with_the_code_may_ask() {
    let (pau, eve, max) = (node("Pau").await, node("Eve").await, node("Max").await);
    introduce(&pau, &eve);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    reveal(&pau, &eve, &invite).await;
    reveal(&pau, &max, &invite).await;
    eve.enter_code(&invite.short_code).await.unwrap();
    befriend_by(&pau, &max, &invite.short_code).await;
    assert_eq!(pau.store().read(|s| s.friends.len()), 1);
}

#[tokio::test]
async fn own_code_is_refused_without_using_it_up() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    assert!(matches!(
        redeem_error(pau.enter_code(&invite.short_code).await),
        RedeemError::OwnInvite
    ));
    reveal(&pau, &max, &invite).await;
    befriend_by(&pau, &max, &invite.short_code).await;
}

/// Someone who saw the meeting's id (it is not secret) but lacks the code gets nothing, and
/// however often they try, the code keeps working.
#[tokio::test]
async fn wrong_attempts_do_not_block_the_code() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    introduce(&pau, &max);
    let invite = pau.create_invite().await.unwrap();
    reveal(&pau, &max, &invite).await;
    let meeting = pau.short_code_addr(&invite.id).unwrap();

    let stranger = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let guess = ShortCode::random().derive().access;
    for _ in 0..10 {
        let conn = stranger.connect(meeting.clone(), MEET_ALPN).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let request = MeetRequest {
            access: guess.clone(),
        };
        write_frame(&mut send, &request).await.unwrap();
        send.finish().unwrap();
        let response: MeetResponse = read_frame(&mut recv).await.unwrap();
        assert!(matches!(
            response,
            MeetResponse::Refused {
                reason: MeetRefusal::WrongCode
            }
        ));
        conn.close(0u32.into(), b"");
    }
    stranger.close().await;
    befriend_by(&pau, &max, &invite.short_code).await;
}
