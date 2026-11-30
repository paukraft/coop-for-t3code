//! Joining a session by its code between real nodes: Pau hosts, Lisa is someone new,
//! Max a friend. Loopback has no discovery, so [`reveal`] tells the asker where a session's
//! short code answers, as n0 discovery would.

mod common;

use std::time::Duration;

use common::{befriend, eventually, introduce, node, node_with, restart, wait_online};
use coop_core::store::Share;
use coop_core::wire::meet::{MeetRequest, MeetResponse, ShortCode};
use coop_core::wire::pair::{
    Commitment, INVITE_VERSION, Invite, JoinReveal, Nonce, PairRequest, PairResponse,
    SESSION_CODE_VERSION,
};
use coop_core::wire::{MEET_ALPN, PAIR_ALPN, read_frame, write_frame};
use coop_core::{
    JoinStatus, Knock, Node, NodeEvent, RedeemError, SessionError, SessionView, ShortCodeStatus,
};
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode, SecretKey};
use tokio::sync::broadcast;

fn ports(ports: impl IntoIterator<Item = u16>) -> Share {
    Share {
        extra_ports: ports.into_iter().collect(),
        ..Share::default()
    }
}

fn session(node: &Node, id: &str) -> SessionView {
    node.sessions().into_iter().find(|s| s.id == id).unwrap()
}

/// Waits until session `id`'s short code is ready, and lets `asker` find it.
async fn reveal(host: &Node, asker: &Node, id: &str) {
    eventually("the session's code ready", || {
        session(host, id).code_status == Some(ShortCodeStatus::Ready)
    })
    .await;
    asker.add_addr(host.session_code_addr(id).unwrap());
}

/// The ports `node` is offered by `friend`.
fn offered(node: &Node, friend: &Node) -> Vec<u16> {
    let remote = node.friend(&friend.id()).and_then(|friend| friend.remote);
    remote
        .map(|remote| remote.ports.iter().map(|shared| shared.port).collect())
        .unwrap_or_default()
}

/// `host`'s knocks, once there are `count`.
async fn knocks(host: &Node, count: usize) -> Vec<Knock> {
    eventually("the knocks", || host.knocks().len() == count).await;
    host.knocks()
}

async fn ended_as(asker: &Node, status: JoinStatus) {
    eventually(&format!("the request {status:?}"), || {
        asker
            .joining()
            .is_some_and(|joining| joining.status == status)
    })
    .await;
}

fn redeem_error(result: anyhow::Result<impl std::fmt::Debug>) -> RedeemError {
    match result.unwrap_err().downcast::<RedeemError>() {
        Ok(error) => error,
        Err(other) => panic!("not a redeem error: {other:#}"),
    }
}

fn drain(events: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn friends(a: &Node, b: &Node) -> bool {
    a.store().read(|s| s.is_friend(&b.id()))
}

#[tokio::test]
async fn someone_new_asks_with_the_code_and_is_let_in() {
    let (pau, lisa) = (node("Pau").await, node("Lisa").await);
    introduce(&pau, &lisa);
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), true)
        .await
        .unwrap();
    let code = session(&pau, &jam).code;
    assert_eq!(code.len(), 9);
    reveal(&pau, &lisa, &jam).await;
    let mut events = pau.events();

    // Typed sloppily.
    let asked = lisa.enter_code(&code.to_lowercase()).await.unwrap();
    let joining = lisa.joining().unwrap();
    assert_eq!(asked, joining);
    assert_eq!(
        (joining.host, joining.host_name.as_str(), joining.friend),
        (pau.id(), "Pau", None)
    );
    assert_eq!(joining.status, JoinStatus::Waiting);
    let check = joining.check.unwrap();

    let knock = knocks(&pau, 1).await.remove(0);
    assert_eq!(
        (knock.friend, knock.name.as_str(), knock.text.as_str()),
        (None, "Lisa", "")
    );
    assert_eq!(knock.session.as_deref(), Some(jam.as_str()));
    assert_eq!(knock.check.as_deref(), Some(check.as_str()), "both see it");
    assert!(drain(&mut events).contains(&NodeEvent::Knocked(knock.clone())));
    assert!(!friends(&pau, &lisa), "a pending request grants nothing");
    assert!(session(&pau, &jam).friends.is_empty());

    pau.accept_knock(&knock.id).unwrap();
    ended_as(&lisa, JoinStatus::Accepted).await;
    assert!(friends(&pau, &lisa) && friends(&lisa, &pau));
    assert_eq!(pau.friend(&lisa.id()).unwrap().name, "Lisa");
    assert_eq!(session(&pau, &jam).friends, [lisa.id()].into());
    assert!(pau.knocks().is_empty());
    wait_online(&pau, &lisa).await;
    eventually("the session's port offered", || {
        offered(&lisa, &pau) == [7777]
    })
    .await;
    eventually("Lisa sees Jam", || {
        lisa.friend(&pau.id())
            .and_then(|pau| pau.remote)
            .is_some_and(|remote| remote.sessions.iter().any(|s| s.id == jam && s.live))
    })
    .await;
    assert!(lisa.cancel_join(), "dismissed");
    assert!(lisa.joining().is_none() && !lisa.cancel_join());
}

#[tokio::test]
async fn declined_cancelled_and_abandoned_requests_go() {
    let (pau, lisa) = (node("Pau").await, node("Lisa").await);
    introduce(&pau, &lisa);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let link = session(&pau, &jam).link;
    assert!(link.starts_with("coop-for-t3code://join/"));

    assert!(lisa.enter_code(&link).await.is_ok());
    let knock = knocks(&pau, 1).await.remove(0);
    assert!(pau.dismiss_knock(&knock.id));
    ended_as(&lisa, JoinStatus::Declined).await;
    assert!(pau.knocks().is_empty());
    assert!(!friends(&pau, &lisa) && !friends(&lisa, &pau));

    // Asked again, a new request replaces the one before, finished or waiting.
    lisa.enter_code(&link).await.unwrap();
    let first = knocks(&pau, 1).await.remove(0);
    lisa.enter_code(&link).await.unwrap();
    assert_eq!(lisa.joining().unwrap().status, JoinStatus::Waiting);
    eventually("the newer request in its place", || {
        let knocks = pau.knocks();
        knocks.len() == 1 && knocks[0].id != first.id
    })
    .await;
    assert!(lisa.cancel_join());
    knocks(&pau, 0).await;
    assert!(!lisa.cancel_join(), "nothing left");

    // A fourth ask within the minute is refused before it is listed.
    assert!(matches!(
        redeem_error(lisa.enter_code(&link).await),
        RedeemError::Busy
    ));
    assert!(pau.knocks().is_empty());

    // Gone with the asker.
    let ada = node("Ada").await;
    introduce(&pau, &ada);
    ada.enter_code(&link).await.unwrap();
    knocks(&pau, 1).await;
    ada.shutdown().await;
    knocks(&pau, 0).await;
    assert!(!friends(&pau, &ada));
}

#[tokio::test]
async fn a_request_waits_only_so_long() {
    let short = |config: &mut coop_core::NodeConfig| config.join_timeout = Duration::from_secs(2);
    let (pau, lisa) = (
        node_with("Pau", short).await,
        node_with("Lisa", short).await,
    );
    introduce(&pau, &lisa);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    lisa.enter_code(&session(&pau, &jam).link).await.unwrap();
    knocks(&pau, 1).await;
    ended_as(&lisa, JoinStatus::TimedOut).await;
    knocks(&pau, 0).await;
    assert!(!friends(&pau, &lisa));
}

#[tokio::test]
async fn a_friend_asks_by_code_while_it_runs_and_while_it_is_off() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), ports([7777]), true)
        .await
        .unwrap();
    reveal(&pau, &max, &jam).await;

    // Hidden by Max, joining shows Pau again: after a wait, and at once.
    max.set_hidden(&pau.id(), true).unwrap();
    let code = session(&pau, &jam).code;
    max.enter_code(&code).await.unwrap();
    let joining = max.joining().unwrap();
    assert_eq!((joining.friend, joining.check), (Some(pau.id()), None));
    assert_eq!(joining.session_name.as_deref(), Some("Jam"));
    let knock = knocks(&pau, 1).await.remove(0);
    assert_eq!(
        (knock.friend, knock.name.as_str(), knock.check),
        (Some(max.id()), "Max", None),
        "known by their key"
    );
    pau.accept_knock(&knock.id).unwrap();
    ended_as(&max, JoinStatus::Accepted).await;
    assert!(!max.friend(&pau.id()).unwrap().hidden);
    eventually("the session's port offered", || {
        offered(&max, &pau) == [7777]
    })
    .await;
    // In it already, asking again by its code: in at once, no knock.
    max.set_hidden(&pau.id(), true).unwrap();
    max.enter_code(&code).await.unwrap();
    assert_eq!(max.joining().unwrap().status, JoinStatus::Accepted);
    assert!(!max.friend(&pau.id()).unwrap().hidden);
    assert!(pau.knocks().is_empty());
    max.cancel_join();

    // Off, its short code is not published; its link reaches me, asking me to start it.
    pau.stop_session(&jam).unwrap();
    pau.remove_from_session(&jam, &max.id()).unwrap();
    eventually("nothing offered", || offered(&max, &pau).is_empty()).await;
    assert_eq!(session(&pau, &jam).code_status, None);
    max.enter_code(&session(&pau, &jam).link).await.unwrap();
    let knock = knocks(&pau, 1).await.remove(0);
    assert_eq!(
        (knock.friend, knock.session.as_deref()),
        (Some(max.id()), Some(jam.as_str()))
    );
    pau.accept_knock(&knock.id).unwrap();
    assert!(session(&pau, &jam).live_since.is_some(), "started");
    ended_as(&max, JoinStatus::Accepted).await;
    eventually("offered again", || offered(&max, &pau) == [7777]).await;
}

#[tokio::test]
async fn a_new_code_ends_the_old_one() {
    let (pau, lisa) = (node("Pau").await, node("Lisa").await);
    introduce(&pau, &lisa);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let old = session(&pau, &jam);
    reveal(&pau, &lisa, &jam).await;
    lisa.enter_code(&old.link).await.unwrap();
    knocks(&pau, 1).await;

    pau.new_session_code(&jam).await.unwrap();
    ended_as(&lisa, JoinStatus::Declined).await;
    assert!(pau.knocks().is_empty());
    let new = session(&pau, &jam);
    assert!(new.code != old.code && new.link != old.link);
    assert_eq!(
        refusal(pau.new_session_code("nope").await),
        SessionError::Unknown("nope".into())
    );
    for own in [&new.code, &new.link] {
        assert!(matches!(
            redeem_error(pau.enter_code(own).await),
            RedeemError::OwnSession
        ));
    }

    assert!(matches!(
        redeem_error(lisa.enter_code(&old.link).await),
        RedeemError::CodeGone
    ));
    reveal(&pau, &lisa, &jam).await;
    assert!(matches!(
        redeem_error(lisa.enter_code(&old.code).await),
        RedeemError::NoSuchCode
    ));
    assert!(lisa.enter_code(&new.code).await.is_ok());
    knocks(&pau, 1).await;
}

fn refusal<T: std::fmt::Debug>(result: anyhow::Result<T>) -> SessionError {
    result.unwrap_err().downcast().unwrap()
}

/// Lisa and another device that also calls itself Lisa ask with the same code: the host sees
/// two requests, each with the check number its asker sees, and lets in only the one accepted.
#[tokio::test]
async fn two_devices_with_one_code_and_one_name_are_told_apart() {
    let (pau, lisa, eve) = (node("Pau").await, node("Lisa").await, node("Lisa").await);
    introduce(&pau, &lisa);
    introduce(&pau, &eve);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let link = session(&pau, &jam).link;
    let check = |node: &Node| node.joining().unwrap().check.unwrap();
    lisa.enter_code(&link).await.unwrap();
    eve.enter_code(&link).await.unwrap();
    // Each request draws its own digits; two may match (1 in 10^4): asking again draws anew.
    while check(&eve) == check(&lisa) {
        eve.enter_code(&link).await.unwrap();
    }
    let knocks = knocks(&pau, 2).await;
    let by_check = |node: &Node| {
        let check = check(node);
        knocks
            .iter()
            .find(|knock| knock.check.as_deref() == Some(check.as_str()))
            .unwrap()
            .clone()
    };
    let (theirs, others) = (by_check(&lisa), by_check(&eve));
    assert!(theirs.id != others.id);
    assert_eq!(
        (theirs.name.as_str(), others.name.as_str()),
        ("Lisa", "Lisa")
    );

    pau.accept_knock(&theirs.id).unwrap();
    ended_as(&lisa, JoinStatus::Accepted).await;
    assert!(friends(&pau, &lisa) && !friends(&pau, &eve));
    assert_eq!(session(&pau, &jam).friends, [lisa.id()].into());
    assert_eq!(eve.joining().unwrap().status, JoinStatus::Waiting);
    assert_eq!(pau.knocks()[0].id, others.id);
}

#[tokio::test]
async fn a_restart_keeps_the_code_and_ends_the_session() {
    let (pau, max, lisa) = (node("Pau").await, node("Max").await, node("Lisa").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let before = session(&pau, &jam);

    let pau = restart(&max, pau).await;
    let after = session(&pau, &jam);
    assert_eq!((&after.code, &after.link), (&before.code, &before.link));
    assert_eq!((after.live_since, after.code_status), (None, None));

    // Its link reaches me while it is ended: someone new learns that it is not running (and
    // its name, holding its secret), and nothing is listed.
    introduce(&pau, &lisa);
    let told = lisa.enter_code(&before.link).await.unwrap();
    assert_eq!(
        (
            told.status,
            told.session_name.as_deref(),
            told.host_name.as_str()
        ),
        (JoinStatus::NotRunning, Some("Jam"), "Pau")
    );
    assert!(pau.knocks().is_empty());

    pau.start_session(&jam).unwrap();
    reveal(&pau, &lisa, &jam).await;
    assert!(lisa.enter_code(&before.code).await.is_ok());
    knocks(&pau, 1).await;
}

/// A stranger's endpoint sending `request` to `host` on `coop/pair/1`; challenged, it reveals `reveal`. Returns the connection and the
/// answer after that, or `None` if the host closed instead.
async fn raw_ask(
    stranger: &Endpoint,
    host: &Node,
    request: &PairRequest,
    reveal: Nonce,
) -> (iroh::endpoint::Connection, Option<PairResponse>) {
    let conn = stranger.connect(host.addr(), PAIR_ALPN).await.unwrap();
    let answer = async {
        let (mut send, mut recv) = conn.open_bi().await?;
        write_frame(&mut send, request).await?;
        let first = read_frame::<PairResponse>(&mut recv).await?;
        let PairResponse::Challenge { .. } = first else {
            return anyhow::Ok(first);
        };
        write_frame(&mut send, &JoinReveal { value: reveal }).await?;
        send.finish()?;
        anyhow::Ok(read_frame::<PairResponse>(&mut recv).await?)
    };
    let answer = tokio::time::timeout(Duration::from_secs(10), answer).await;
    (conn, answer.ok().and_then(Result::ok))
}

/// A request by code with `secret`, committed to `value`.
fn join(secret: &Nonce, value: &Nonce) -> PairRequest {
    PairRequest {
        nonce: secret.clone(),
        name: "Spam".into(),
        commit: Commitment::to(value),
    }
}

async fn stranger() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// The host sends its value only after the asker's commitment, and takes no reveal but the
/// committed one: an asker cannot pick its value after seeing the host's, and so cannot steer
/// the number.
#[tokio::test]
async fn the_check_cannot_be_steered() {
    let pau = node("Pau").await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let secret = Invite::parse(&session(&pau, &jam).link).unwrap().nonce;
    let committed = Nonce::random();

    // Revealing another value than the one committed to: refused, nothing listed.
    let (_conn, answer) = raw_ask(
        &stranger().await,
        &pau,
        &join(&secret, &committed),
        Nonce::random(),
    )
    .await;
    assert!(
        matches!(answer, Some(PairResponse::Rejected { .. })),
        "{answer:?}"
    );
    assert!(pau.knocks().is_empty() && pau.friends().is_empty());

    // Done right, it is listed with the number both sides compute.
    let asker = stranger().await;
    let (_conn, answer) =
        raw_ask(&asker, &pau, &join(&secret, &committed), committed.clone()).await;
    assert!(
        matches!(answer, Some(PairResponse::Waiting { .. })),
        "{answer:?}"
    );
    assert_eq!(knocks(&pau, 1).await[0].name, "Spam");
}

/// Someone holding a session's code answers at its meeting, pointing the asker at another
/// endpoint (their own, with the session's real secret, as a session's code or as a friend
/// invite of theirs): the asker refuses it, and dials nobody.
#[tokio::test]
async fn a_forged_answer_to_a_code_is_refused() {
    let (pau, lisa) = (node("Pau").await, node("Lisa").await);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let real = session(&pau, &jam);
    let secret = Invite::parse(&real.link).unwrap().nonce;
    let eve = stranger().await;
    let forgeries = [
        Invite {
            endpoint_id: eve.id(),
            name: "Pau".into(),
            nonce: secret,
            session: "Jam".into(),
            v: SESSION_CODE_VERSION,
        },
        Invite {
            endpoint_id: eve.id(),
            name: "Pau".into(),
            nonce: Nonce::random(),
            session: String::new(),
            v: INVITE_VERSION,
        },
    ];
    for forged in forgeries {
        let meeting = forged_meeting(&real.code, forged).await;
        lisa.add_addr(meeting.addr());
        assert!(matches!(
            redeem_error(lisa.enter_code(&real.code).await),
            RedeemError::Mismatch
        ));
        meeting.close().await;
    }
    assert!(lisa.friends().is_empty() && lisa.joining().is_none());
    assert!(pau.knocks().is_empty());
}

/// A meeting endpoint for `code`, as anyone holding it can run, answering with `invite`.
async fn forged_meeting(code: &str, invite: Invite) -> Endpoint {
    let keys = ShortCode::parse(code).unwrap().derive();
    let meeting = Endpoint::builder(presets::Minimal)
        .secret_key(keys.secret_key)
        .alpns(vec![MEET_ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let serving = meeting.clone();
    tokio::spawn(async move {
        while let Some(incoming) = serving.accept().await {
            let Ok(conn) = incoming.await else { continue };
            let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                continue;
            };
            let _: Result<MeetRequest, _> = read_frame(&mut recv).await;
            let answer = MeetResponse::Invite {
                invite: invite.clone(),
            };
            let _ = write_frame(&mut send, &answer).await;
            let _ = send.finish();
            let _ = conn.closed().await;
        }
    });
    meeting
}

/// Strangers holding connections open block nobody; held requests are capped per session.
#[tokio::test]
async fn strangers_cannot_block_or_flood_the_host() {
    let (pau, lisa) = (node("Pau").await, node("Lisa").await);
    introduce(&pau, &lisa);
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    let link = session(&pau, &jam).link;
    let secret = Invite::parse(&link).unwrap().nonce;

    // Many connections that say nothing, holding every place a stranger has before proving
    // anything, and more: Lisa still gets in.
    let idle = futures_util::future::join_all((0..12).map(|_| stranger())).await;
    let mut held = Vec::new();
    for stranger in &idle {
        held.push(stranger.connect(pau.addr(), PAIR_ALPN).await.unwrap());
    }
    assert!(lisa.enter_code(&link).await.is_ok());
    knocks(&pau, 1).await;
    // Those that said nothing are let go within a few seconds.
    eventually("the idle connections closed", || {
        held.iter().all(|conn| conn.close_reason().is_some())
    })
    .await;

    // Held requests are capped per session: Lisa's and seven more, the rest are busy.
    let flood = futures_util::future::join_all((0..10).map(|_| stranger())).await;
    let mut answers = Vec::new();
    for stranger in &flood {
        let value = Nonce::random();
        answers.push(raw_ask(stranger, &pau, &join(&secret, &value), value).await);
    }
    let waiting = answers
        .iter()
        .filter(|(_, answer)| matches!(answer, Some(PairResponse::Waiting { .. })))
        .count();
    assert_eq!(waiting, 7, "eight held in all");
    assert!(
        answers
            .iter()
            .filter(|(_, answer)| !matches!(answer, Some(PairResponse::Waiting { .. })))
            .all(|(_, answer)| matches!(answer, Some(PairResponse::Busy)))
    );
    assert_eq!(pau.knocks().len(), 8);
    drop(answers);
    for stranger in flood {
        stranger.close().await;
    }
    knocks(&pau, 1).await;
}
