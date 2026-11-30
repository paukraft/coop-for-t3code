//! "Show in T3 Code" between real nodes: Max hides what Pau shares; Pau serves
//! him nothing, as if paused, cuts what was open, and keeps it so across a restart.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::time::Duration;

use common::{befriend, eventually, node, restart};
use coop_core::store::{ProjectShare, Share, SharePolicy};
use coop_core::wire::control::PeerState;
use coop_core::wire::tunnel::{TunnelRequest, TunnelResponse};
use coop_core::wire::{read_frame, write_frame};
use coop_core::{Alpn, EndpointId, Node, RecvStream, SendStream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A TCP echo server on a free loopback port.
async fn echo_server() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = socket.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    port
}

/// Pau shares the project "game" and `port` with Max.
fn share(pau: &Node, max: &Node, port: u16) {
    let policy = SharePolicy {
        share: Share {
            projects: BTreeMap::from([("game".into(), ProjectShare::default())]),
            extra_ports: BTreeSet::from([port]),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    pau.set_share_policy(&max.id(), policy).unwrap();
}

/// What `friend` last told `node`.
fn told(node: &Node, friend: &EndpointId) -> PeerState {
    let peer = node.peer(friend).unwrap();
    let state = peer.state().borrow().remote.clone();
    state.unwrap_or_default()
}

/// Nothing offered but the base scopes, which keep the friend's T3 Code signed in.
fn serves_nothing(state: &PeerState) -> bool {
    state.scopes == ["orchestration:read"] && state.ports.is_empty() && state.projects.is_empty()
}

/// A tunnel stream from `guest` to `host`'s `port`, past `guest`'s own listeners: only the host
/// can cut it.
async fn raw_tunnel(guest: &Node, host: &Node, port: u16) -> (SendStream, RecvStream) {
    let peer = guest.peer(&host.id()).unwrap();
    let (mut send, mut recv) = peer.open_bi(Alpn::Tunnel).await.unwrap();
    write_frame(&mut send, &TunnelRequest { port })
        .await
        .unwrap();
    let answer: TunnelResponse = read_frame(&mut recv).await.unwrap();
    assert_eq!(answer, TunnelResponse::Open);
    (send, recv)
}

async fn echoes(socket: &mut TcpStream, said: &[u8]) -> bool {
    if socket.write_all(said).await.is_err() {
        return false;
    }
    let mut heard = vec![0; said.len()];
    let read = tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut heard)).await;
    matches!(read, Ok(Ok(_))) && heard == said
}

#[tokio::test]
async fn hiding_makes_the_host_serve_nothing_and_cut_what_was_open() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let port = echo_server().await;
    share(&pau, &max, port);
    eventually("Pau's share reaches Max", || {
        max.friend(&pau.id())
            .is_some_and(|friend| friend.shared_ports.len() == 1)
    })
    .await;
    let local = max.open_tunnel(&pau.id(), port).await.unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"before").await);
    let (_raw_send, mut raw_recv) = raw_tunnel(&max, &pau, port).await;
    let jam = pau
        .create_session("Jam", [].into(), Share::default(), true)
        .await
        .unwrap();
    common::join(&pau, &max, &jam).await;

    max.set_hidden(&pau.id(), true).unwrap();
    eventually("Pau knows", || {
        pau.friend(&max.id()).unwrap().hidden_by_peer
    })
    .await;
    eventually("Pau serves nothing, sessions aside", || {
        let told = told(&max, &pau.id());
        serves_nothing(&told) && told.sessions.len() == 1 && told.sessions[0].id == jam
    })
    .await;
    let view = max.friend(&pau.id()).unwrap();
    assert!(view.hidden && view.shared_ports.is_empty());
    let mut buf = [0; 1];
    let cut = tokio::time::timeout(Duration::from_secs(5), raw_recv.read(&mut buf)).await;
    assert!(
        matches!(cut, Ok(Ok(None) | Err(_))),
        "the host cut the open tunnel"
    );
    assert!(!echoes(&mut socket, b"after").await, "and Max's listener");
    assert!(max.open_tunnel(&pau.id(), port).await.is_err());

    max.set_hidden(&pau.id(), false).unwrap();
    eventually("Pau serves again", || {
        let told = told(&max, &pau.id());
        !told.scopes.is_empty() && told.ports.len() == 1 && told.projects == ["game"]
    })
    .await;
    assert!(!pau.friend(&max.id()).unwrap().hidden_by_peer);
    assert!(!max.friend(&pau.id()).unwrap().hidden);
    let local = max.open_tunnel(&pau.id(), port).await.unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"again").await);
}

#[tokio::test]
async fn hiding_is_shown_while_it_lasts_and_holds_across_a_host_restart() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    share(&pau, &max, echo_server().await);
    eventually("Pau's share reaches Max", || {
        told(&max, &pau.id()).projects == ["game"]
    })
    .await;
    // Max opens Pau's ports by himself, but not while he hides Pau.
    max.set_auto_open_ports(&pau.id(), true).unwrap();
    max.set_hidden(&pau.id(), true).unwrap();
    eventually("Pau serves nothing", || {
        let view = max.friend(&pau.id()).unwrap();
        view.remote.as_ref().is_some_and(serves_nothing) && view.shared_ports.is_empty()
    })
    .await;
    assert!(pau.friend(&max.id()).unwrap().hidden_by_peer);

    let pau = restart(&max, pau).await;
    assert!(pau.friend(&max.id()).unwrap().hidden_by_peer, "persisted");
    assert!(
        serves_nothing(&told(&max, &pau.id())),
        "nothing offered from the first moment"
    );
    assert!(max.friend(&pau.id()).unwrap().shared_ports.is_empty());

    max.set_hidden(&pau.id(), false).unwrap();
    eventually("shown again, the port opens by itself", || {
        let view = max.friend(&pau.id()).unwrap();
        view.shared_ports
            .iter()
            .any(|port| port.local_port.is_some())
    })
    .await;
    assert!(!pau.friend(&max.id()).unwrap().hidden_by_peer);
}
