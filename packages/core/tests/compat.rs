//! Every later version works with v1. `v1/` holds v1's messages and state file as it
//! wrote them. They are frozen: a change that fails here breaks v1, so change the code instead.
//! What a later protocol or state format adds gets files of its own.

use std::fmt::Debug;

use coop_core::store::{STATE_FILE, Store};
use coop_core::wire::control::ControlMessage;
use coop_core::wire::meet::{MeetRequest, MeetResponse};
use coop_core::wire::pair::{Commitment, Invite, JoinReveal, PairRequest, PairResponse};
use coop_core::wire::t3::{
    AUTH_MARKER, Access, CloseFrame, T3Request, T3Response, WsFrame, write_ws_frame,
};
use coop_core::wire::tunnel::{TunnelRequest, TunnelResponse};
use coop_core::wire::{
    CONTROL_ALPN, MAX_HEADER, MEET_ALPN, PAIR_ALPN, T3_ALPN, TUNNEL_ALPN, write_frame,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Asserts that `new` still says all that `v1` does, the same way. It may have more fields: v1
/// ignores those it does not know.
fn assert_keeps(v1: &Value, new: &Value, at: &str) {
    match (v1, new) {
        (Value::Object(v1), Value::Object(new)) => {
            for (key, value) in v1 {
                let at = format!("{at}.{key}");
                let kept = new.get(key).unwrap_or_else(|| panic!("{at} is gone"));
                assert_keeps(value, kept, &at);
            }
        }
        (Value::Array(v1), Value::Array(new)) => {
            assert_eq!(v1.len(), new.len(), "{at}");
            for (i, (value, kept)) in v1.iter().zip(new).enumerate() {
                assert_keeps(value, kept, &format!("{at}[{i}]"));
            }
        }
        _ => assert_eq!(v1, new, "{at}"),
    }
}

/// This version reads each of v1's `kind` messages, and writes it so that v1 reads the same.
fn assert_message<T: Serialize + DeserializeOwned + Debug>(wire: &Value, kind: &str) {
    for (i, v1) in wire[kind].as_array().unwrap().iter().enumerate() {
        let at = format!("{kind}[{i}]");
        let read: T =
            serde_json::from_value(v1.clone()).unwrap_or_else(|error| panic!("{at}: {error}"));
        assert_keeps(v1, &serde_json::to_value(&read).unwrap(), &at);
    }
}

fn wire() -> Value {
    serde_json::from_str(include_str!("v1/wire.json")).unwrap()
}

#[test]
fn messages_are_v1s_both_ways() {
    let wire = wire();
    assert_message::<ControlMessage>(&wire, "control");
    assert_message::<PairRequest>(&wire, "pairRequest");
    assert_message::<JoinReveal>(&wire, "joinReveal");
    assert_message::<PairResponse>(&wire, "pairResponse");
    assert_message::<MeetRequest>(&wire, "meetRequest");
    assert_message::<MeetResponse>(&wire, "meetResponse");
    assert_message::<T3Request>(&wire, "t3Request");
    assert_message::<T3Response>(&wire, "t3Response");
    assert_message::<TunnelRequest>(&wire, "tunnelRequest");
    assert_message::<TunnelResponse>(&wire, "tunnelResponse");
}

#[test]
fn control_ignores_what_a_newer_version_adds() {
    let mut state = wire()["control"][0].clone();
    let known: ControlMessage = serde_json::from_value(state.clone()).unwrap();
    state["features"] = serde_json::json!(["new"]);
    state["sessions"][0]["new"] = true.into();
    assert_eq!(
        serde_json::from_value::<ControlMessage>(state).unwrap(),
        known
    );
    assert_eq!(
        serde_json::from_str::<ControlMessage>(r#"{"type":"new","x":1}"#).unwrap(),
        ControlMessage::Unknown
    );
}

/// The links and, through them, the short code's derivation inputs. The derivations themselves
/// are pinned beside their code (`wire::meet`, `wire::pair`).
#[test]
fn links_are_v1s_both_ways() {
    for link in wire()["links"].as_array().unwrap() {
        let link = link.as_str().unwrap();
        let payload = |link: &str| -> Value {
            use base64::Engine;
            let (_, payload) = link.rsplit_once('/').unwrap();
            let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .unwrap();
            serde_json::from_slice(&json).unwrap()
        };
        let written = Invite::parse(link).unwrap().to_code();
        assert_eq!(
            link.rsplit_once('/').unwrap().0,
            written.rsplit_once('/').unwrap().0
        );
        assert_keeps(&payload(link), &payload(&written), link);
    }
}

#[test]
fn a_request_commits_as_v1_does() {
    let wire = wire();
    let reveal: JoinReveal = serde_json::from_value(wire["joinReveal"][0].clone()).unwrap();
    let commit: Commitment =
        serde_json::from_value(wire["pairRequest"][0]["commit"].clone()).unwrap();
    assert!(commit.opens(&reveal.value));
}

#[tokio::test]
async fn protocol_names_and_framing_are_v1s() {
    assert_eq!(PAIR_ALPN, b"coop/pair/1");
    assert_eq!(MEET_ALPN, b"coop-for-t3code/meet/1");
    assert_eq!(CONTROL_ALPN, b"coop/control/1");
    assert_eq!(T3_ALPN, b"coop/t3/1");
    assert_eq!(TUNNEL_ALPN, b"coop/tunnel/1");
    // v1 reads no longer frame.
    assert_eq!(MAX_HEADER, 64 * 1024);
    assert_eq!(AUTH_MARKER, "x-coop-auth");
    let markers = [
        Access::Client,
        Access::UrlToken,
        Access::Public,
        Access::Link,
    ];
    assert_eq!(
        markers.map(Access::marker),
        ["client", "url-token", "none", "link"]
    );

    let mut frame = Vec::new();
    write_frame(&mut frame, &TunnelRequest { port: 80 })
        .await
        .unwrap();
    assert_eq!(frame, b"\0\0\0\x0b{\"port\":80}");
    let close = CloseFrame {
        code: 1012,
        reason: "x".into(),
    };
    for (frame, bytes) in [
        (WsFrame::Text("x".into()), &b"\0\0\0\0\x01x"[..]),
        (WsFrame::Binary("x".into()), b"\x01\0\0\0\x01x"),
        (WsFrame::Ping("x".into()), b"\x02\0\0\0\x01x"),
        (WsFrame::Pong("x".into()), b"\x03\0\0\0\x01x"),
        (WsFrame::Close(None), b"\x04\0\0\0\0"),
        (WsFrame::Close(Some(close)), b"\x04\0\0\0\x03\x03\xf4x"),
    ] {
        let mut written = Vec::new();
        write_ws_frame(&mut written, &frame).await.unwrap();
        assert_eq!(written, bytes, "{frame:?}");
    }
}

/// Nothing v1 saved is lost. A later format may save it differently: then compare what was read
/// instead.
#[test]
fn v1s_saved_data_is_kept() {
    let v1: Value = serde_json::from_str(include_str!("v1/state.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_FILE);
    std::fs::write(&path, v1.to_string()).unwrap();
    let store = Store::open(dir.path()).unwrap();
    // Any change writes the whole state.
    store.update(|s| s.display_name = "Max".into()).unwrap();
    store.update(|s| s.display_name = "Pau".into()).unwrap();
    let saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_keeps(&v1, &saved, "state");
}
