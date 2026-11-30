//! Knocks between real nodes: Max asks Pau for access; what Pau keeps of it, and
//! when it goes away.

mod common;

use common::{befriend, eventually, invited, join, node, online};
use coop_core::store::Share;
use coop_core::{Knock, Node, NodeEvent, SessionError};
use tokio::sync::broadcast;

/// `node`'s one pending knock, once it is there.
async fn knocked(node: &Node, what: &str) -> Knock {
    eventually(what, || node.knocks().len() == 1).await;
    node.knocks().remove(0)
}

fn drain(events: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[tokio::test]
async fn a_knock_arrives_with_its_session_and_note_and_is_told() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), false)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    eventually("Max sees Jam", || {
        max.friend(&pau.id())
            .and_then(|pau| pau.remote)
            .is_some_and(|remote| remote.sessions.len() == 1)
    })
    .await;
    let mut events = pau.events();

    max.knock(&pau.id(), Some(&jam), "  can I join?\u{202E}\n ")
        .unwrap();
    let knock = knocked(&pau, "the knock arrives").await;
    assert_eq!(knock.friend, Some(max.id()));
    assert_eq!((knock.name.as_str(), knock.check.as_deref()), ("Max", None));
    assert_eq!(knock.session.as_deref(), Some(jam.as_str()));
    assert_eq!(knock.text, "can I join?");
    // The list's changes are told about once a second; befriending just made some.
    let mut heard = Vec::new();
    eventually("both told", || {
        heard.extend(drain(&mut events));
        heard.contains(&NodeEvent::Knocks) && heard.contains(&NodeEvent::Knocked(knock.clone()))
    })
    .await;

    let unknown = max.knock(&pau.id(), Some("no-such-session"), "");
    assert_eq!(
        unknown.unwrap_err().downcast::<SessionError>().unwrap(),
        SessionError::Unknown("no-such-session".into()),
        "only a session they tell me of"
    );
}

#[tokio::test]
async fn a_knock_goes_on_dismissal_removal_and_when_they_gain_a_live_session() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), false)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    let ask = || max.knock(&pau.id(), None, "please").unwrap();

    ask();
    let first = knocked(&pau, "first").await;
    assert!(pau.dismiss_knock(&first.id));
    assert!(pau.knocks().is_empty());
    assert!(!pau.dismiss_knock(&first.id), "none left");

    ask();
    knocked(&pau, "second").await;
    pau.create_session("Solo", [].into(), Share::default(), true)
        .await
        .unwrap();
    assert_eq!(pau.knocks().len(), 1, "not a session of theirs");
    pau.start_session(&jam).unwrap();
    assert!(pau.knocks().is_empty());

    ask();
    knocked(&pau, "third").await;
    let now = pau
        .create_session("Now", [max.id()].into(), Share::default(), true)
        .await
        .unwrap();
    assert_eq!(
        pau.knocks().len(),
        1,
        "invited to a live one answers nothing"
    );
    eventually("Max is invited", || !invited(&max, &pau.id()).is_empty()).await;
    max.accept_session_invite(&pau.id(), &now).unwrap();
    eventually("taking it answers it", || pau.knocks().is_empty()).await;

    ask();
    knocked(&pau, "joining a live one").await;
    pau.remove_from_session(&jam, &max.id()).unwrap();
    assert_eq!(pau.knocks().len(), 1, "leaving one answers nothing");
    join(&pau, &max, &jam).await;
    assert!(pau.knocks().is_empty(), "joined a live session");

    ask();
    knocked(&pau, "fourth").await;
    pau.remove_friend(&max.id()).unwrap();
    eventually("removed with them", || pau.knocks().is_empty()).await;
}

#[tokio::test]
async fn knocking_shows_them_again_and_needs_them_online() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    max.set_hidden(&pau.id(), true).unwrap();
    max.knock(&pau.id(), None, "").unwrap();
    assert!(!max.friend(&pau.id()).unwrap().hidden);
    knocked(&pau, "the knock arrives").await;

    max.set_hidden(&pau.id(), true).unwrap();
    pau.shutdown().await;
    eventually("Pau offline", || !online(&max, &pau.id())).await;
    assert!(max.knock(&pau.id(), None, "hello?").is_err());
    assert!(
        max.friend(&pau.id()).unwrap().hidden,
        "a knock that failed changes nothing"
    );
    assert!(max.knock(&max.id(), None, "").is_err(), "not a friend");
}

#[tokio::test]
async fn starting_asks_the_last_run_again_but_not_who_asked_to_start() {
    let (pau, max, ada) = (node("Pau").await, node("Max").await, node("Ada").await);
    befriend(&pau, &max).await;
    befriend(&pau, &ada).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    join(&pau, &ada, &jam).await;
    pau.stop_session(&jam).unwrap();
    eventually("Max sees it ended", || {
        max.friend(&pau.id())
            .and_then(|pau| pau.remote)
            .is_some_and(|remote| remote.sessions.iter().any(|s| s.id == jam && !s.live))
    })
    .await;

    max.knock(&pau.id(), Some(&jam), "again?").unwrap();
    let knock = knocked(&pau, "Max asks to start it").await;
    pau.accept_knock(&knock.id).unwrap();
    let session = pau.sessions().remove(0);
    assert!(session.live_since.is_some(), "started");
    assert_eq!(session.friends, [max.id()].into(), "he asked: in");
    assert_eq!(session.invited, [ada.id()].into(), "she is asked again");
}

#[tokio::test]
async fn starting_answers_a_knock_naming_it_with_an_invite() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    join(&pau, &max, &jam).await;
    pau.stop_session(&jam).unwrap();
    eventually("Max sees it ended", || {
        max.friend(&pau.id())
            .and_then(|pau| pau.remote)
            .is_some_and(|remote| remote.sessions.iter().any(|s| s.id == jam && !s.live))
    })
    .await;
    max.knock(&pau.id(), Some(&jam), "").unwrap();
    knocked(&pau, "Max asks to start it").await;
    pau.start_session(&jam).unwrap();
    assert!(pau.knocks().is_empty(), "started: he is invited");
}
