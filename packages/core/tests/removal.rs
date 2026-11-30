mod common;

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use common::{befriend, eventually, node, online};
use coop_core::OpenError;
use coop_core::store::{Share, SharePolicy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

#[tokio::test]
async fn removing_a_friend_cuts_them_off_at_once() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;

    // A live tunnel from Max into Pau's machine, to see it cut.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    pau.set_share_policy(
        &max.id(),
        SharePolicy {
            share: Share {
                extra_ports: BTreeSet::from([port]),
                ..Share::default()
            },
            ..SharePolicy::default()
        },
    )
    .unwrap();
    eventually("port advertised", || {
        max.friend(&pau.id())
            .is_some_and(|friend| !friend.shared_ports.is_empty())
    })
    .await;
    let local = max.open_tunnel(&pau.id(), port).await.unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    socket.write_all(b"x").await.unwrap();
    let (mut served, _) = listener.accept().await.unwrap();

    let peer = max.peer(&pau.id()).unwrap();
    assert!(pau.remove_friend(&max.id()).unwrap());
    assert!(pau.friends().is_empty());
    assert!(pau.peer(&max.id()).is_none());

    // Max sees it within a round trip, not after an idle timeout.
    let cut = tokio::time::Instant::now();
    eventually("max sees pau offline", || !online(&max, &pau.id())).await;
    assert!(
        cut.elapsed() < Duration::from_secs(3),
        "took {:?}",
        cut.elapsed()
    );
    assert!(matches!(peer.open_t3().await, Err(OpenError::Offline)));

    // The host side of the open tunnel ends too.
    let mut buf = [0; 8];
    let ended = tokio::time::timeout(Duration::from_secs(5), served.read(&mut buf)).await;
    assert!(
        matches!(ended, Ok(Ok(0) | Err(_))),
        "host side of the tunnel closed"
    );

    // Max learns he was removed and stops reaching out, instead of dialling forever.
    eventually("max sees he was removed", || {
        max.friend(&pau.id())
            .is_some_and(|friend| friend.removed_by_peer)
    })
    .await;
    assert!(max.peer(&pau.id()).is_none(), "no longer dialled");
    assert!(!pau.remove_friend(&max.id()).unwrap(), "already gone");

    // Befriended again, both come back.
    befriend(&pau, &max).await;
    assert!(!max.friend(&pau.id()).unwrap().removed_by_peer);
}

#[tokio::test]
async fn removal_ends_a_t3_stream_mid_flight() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    // A host that takes the stream and never answers.
    let (reached, mut arrived) = mpsc::unbounded_channel();
    pau.host.serve_t3_with(Arc::new(move |send, mut recv| {
        let reached = reached.clone();
        Box::pin(async move {
            let _send = send;
            let _ = reached.send(());
            let _ = recv.read_to_end(usize::MAX).await;
        })
    }));
    let peer = max.peer(&pau.id()).unwrap();
    let (mut send, mut recv) = peer.open_t3().await.unwrap();
    send.write_all(b"request in flight").await.unwrap();
    arrived.recv().await.unwrap();

    assert!(pau.remove_friend(&max.id()).unwrap());
    let ended = tokio::time::timeout(Duration::from_secs(3), recv.read_to_end(1 << 16)).await;
    assert!(matches!(ended, Ok(Err(_))), "stream cut: {ended:?}");
    assert!(send.write_all(b"more").await.is_err());
}
