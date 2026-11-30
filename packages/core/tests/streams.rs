mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use common::{DEV_PROJECT, befriend, eventually, node, refused, restart};
use coop_core::store::{ProjectShare, Share, SharePolicy};
use coop_core::wire::t3::{T3Request, T3Response};
use coop_core::wire::tunnel::{TunnelRequest, TunnelResponse};
use coop_core::wire::{read_frame, write_frame};
use coop_core::{Alpn, DevServerSharing, EndpointId, Node, NodeEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

/// A TCP echo server on a free port of `ip`.
async fn echo_server(ip: impl Into<IpAddr>) -> u16 {
    let listener = TcpListener::bind((ip.into(), 0)).await.unwrap();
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

async fn echoes(socket: &mut TcpStream, said: &[u8]) -> bool {
    if socket.write_all(said).await.is_err() {
        return false;
    }
    let mut heard = vec![0; said.len()];
    matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut heard)).await,
        Ok(Ok(_))
    ) && heard == said
}

async fn ends(socket: &mut TcpStream) -> bool {
    let mut buf = [0; 1];
    let ended = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buf)).await;
    matches!(ended, Ok(Ok(0) | Err(_)))
}

/// `Some(local port)` once `friend` advertises `port`: `Some(None)` until it is opened.
fn advertised(node: &Node, friend: &EndpointId, port: u16) -> Option<Option<u16>> {
    node.friend(friend)?
        .shared_ports
        .into_iter()
        .find(|shared| shared.shared.port == port)
        .map(|shared| shared.local_port)
}

fn share_ports(host: &Node, guest: &Node, ports: impl IntoIterator<Item = u16>) {
    let policy = SharePolicy {
        share: Share {
            extra_ports: ports.into_iter().collect(),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    host.set_share_policy(&guest.id(), policy).unwrap();
}

/// Waits until `host` advertises `port` to `guest`, then opens it there.
async fn open(guest: &Node, host: &Node, port: u16) -> u16 {
    eventually("port advertised", || {
        advertised(guest, &host.id(), port).is_some()
    })
    .await;
    guest.open_tunnel(&host.id(), port).await.unwrap()
}

/// What `host` answers when `guest` asks to tunnel to `port`.
async fn ask(guest: &Node, host: &Node, port: u16) -> TunnelResponse {
    try_ask(guest, host, port).await.unwrap()
}

/// What `host` answers when `guest` asks to tunnel to `port`; an error if it drops the stream.
async fn try_ask(guest: &Node, host: &Node, port: u16) -> std::io::Result<TunnelResponse> {
    let peer = guest.peer(&host.id()).unwrap();
    let (mut send, mut recv) = peer.open_bi(Alpn::Tunnel).await.unwrap();
    write_frame(&mut send, &TunnelRequest { port }).await?;
    read_frame(&mut recv).await
}

#[tokio::test]
async fn tunnels_a_shared_port_on_demand_and_drops_it_when_unshared() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let dev_server = echo_server(Ipv4Addr::LOCALHOST).await;

    share_ports(&pau, &max, [dev_server]);
    eventually("port listed", || {
        advertised(&max, &pau.id(), dev_server) == Some(None)
    })
    .await;
    let local = max.open_tunnel(&pau.id(), dev_server).await.unwrap();
    assert_eq!(advertised(&max, &pau.id(), dev_server), Some(Some(local)));
    assert_eq!(
        max.open_tunnel(&pau.id(), dev_server).await.unwrap(),
        local,
        "opening is idempotent"
    );
    // Both run on this machine, so the dev server's own port is taken here: it falls back.
    assert_ne!(local, dev_server);
    assert!(
        max.open_tunnel(&pau.id(), dev_server + 1).await.is_err(),
        "only advertised ports open"
    );

    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"hello through the tunnel").await);
    let mut second = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(
        echoes(&mut second, &[7; 256 << 10]).await,
        "large payloads stream"
    );

    share_ports(&pau, &max, []);
    eventually("listener torn down", || {
        advertised(&max, &pau.id(), dev_server).is_none()
    })
    .await;
    assert!(ends(&mut socket).await, "open tunnel revoked");
    refused(local).await;
}

/// The host revokes an open tunnel on a [`coop_core::seams::Refresh`] alone, with no store
/// change: the dev server went away.
#[tokio::test]
async fn refresh_alone_revokes_an_open_tunnel() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let dev_server = echo_server(Ipv4Addr::LOCALHOST).await;
    let policy = SharePolicy {
        share: Share {
            projects: [(DEV_PROJECT.to_owned(), ProjectShare::default())].into(),
            share_dev_servers: true,
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    pau.set_share_policy(&max.id(), policy).unwrap();
    pau.host.discover(dev_server);
    let local = open(&max, &pau, dev_server).await;
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"up").await);

    pau.host.forget(dev_server);
    assert!(ends(&mut socket).await, "open tunnel revoked");
}

#[tokio::test]
async fn reaches_a_dev_server_on_ipv6_loopback_only() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_err() {
        return; // No IPv6 loopback on this machine.
    }
    let dev_server = echo_server(Ipv6Addr::LOCALHOST).await;
    share_ports(&pau, &max, [dev_server]);
    let local = open(&max, &pau, dev_server).await;
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"hello, ::1").await);
}

#[tokio::test]
async fn takes_at_most_64_ports_and_never_mirrors_privileged_ones() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    share_ports(&pau, &max, (80..).step_by(500).take(100));
    eventually("ports listed", || {
        max.friend(&pau.id())
            .is_some_and(|friend| !friend.shared_ports.is_empty())
    })
    .await;
    let listed = max.friend(&pau.id()).unwrap().shared_ports;
    assert_eq!(listed.len(), 64);
    assert!(listed.iter().all(|shared| shared.local_port.is_none()));

    let local = max.open_tunnel(&pau.id(), 80).await.unwrap();
    assert!(local >= 1024, "port 80 mirrored as {local}");
}

/// A free port on this machine (free right now, at least).
async fn free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    listener.local_addr().unwrap().port()
}

/// The ports `PortShared` announced for `friend` so far.
fn announced(events: &mut broadcast::Receiver<NodeEvent>, friend: &EndpointId) -> Vec<u16> {
    let mut ports = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let NodeEvent::PortShared { friend: from, port } = event
            && from == *friend
        {
            ports.push(port);
        }
    }
    ports
}

#[tokio::test]
async fn opens_shared_ports_automatically_once_turned_on() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let first = echo_server(Ipv4Addr::LOCALHOST).await;

    share_ports(&pau, &max, [first]);
    eventually("port listed", || {
        advertised(&max, &pau.id(), first) == Some(None)
    })
    .await;
    assert!(
        !max.friend(&pau.id()).unwrap().auto_open_ports,
        "off by default"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        advertised(&max, &pau.id(), first),
        Some(None),
        "nothing listens"
    );

    max.set_auto_open_ports(&pau.id(), true).unwrap();
    assert!(max.friend(&pau.id()).unwrap().auto_open_ports);
    eventually("opened once turned on", || {
        advertised(&max, &pau.id(), first).is_some_and(|local| local.is_some())
    })
    .await;
    let local = advertised(&max, &pau.id(), first).unwrap().unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"auto").await);

    // Shared later: opens as it appears, on the same number when that is free here.
    let free = free_port().await;
    share_ports(&pau, &max, [first, free]);
    eventually("new port opened", || {
        advertised(&max, &pau.id(), free).is_some_and(|local| local.is_some())
    })
    .await;
    // Not connected to: on one machine that would reach Max's own listener.
    assert_eq!(advertised(&max, &pau.id(), free), Some(Some(free)));

    // Nothing answers on Pau's port 1, and the tunnel says so once something connects.
    let silent = 1;
    share_ports(&pau, &max, [first, free, silent]);
    eventually("silent port opened", || {
        advertised(&max, &pau.id(), silent).is_some_and(|local| local.is_some())
    })
    .await;
    let silent_local = advertised(&max, &pau.id(), silent).unwrap().unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, silent_local))
        .await
        .unwrap();
    assert!(ends(&mut socket).await);
    let error = |max: &Node| {
        max.friend(&pau.id())
            .unwrap()
            .shared_ports
            .into_iter()
            .find(|shared| shared.shared.port == silent)
            .and_then(|shared| shared.error)
    };
    eventually("error shown", || error(&max).is_some()).await;
    assert_eq!(error(&max).unwrap(), "nothing answers on port 1");

    // Withdrawn: closed.
    share_ports(&pau, &max, [free]);
    eventually("withdrawn port closed", || {
        advertised(&max, &pau.id(), first).is_none()
    })
    .await;
    refused(local).await;

    // Turned off: what it opened closes, what the user opened stays.
    let manual = echo_server(Ipv4Addr::LOCALHOST).await;
    share_ports(&pau, &max, [free, manual]);
    eventually("opened", || {
        advertised(&max, &pau.id(), manual).is_some_and(|local| local.is_some())
    })
    .await;
    let manual_local = max.open_tunnel(&pau.id(), manual).await.unwrap();
    max.set_auto_open_ports(&pau.id(), false).unwrap();
    eventually("auto-opened port closed", || {
        advertised(&max, &pau.id(), free) == Some(None)
    })
    .await;
    assert_eq!(
        advertised(&max, &pau.id(), manual),
        Some(Some(manual_local)),
        "opened by the user"
    );
}

#[tokio::test]
async fn auto_open_survives_reconnects_and_respects_closing() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let mut events = max.events();
    max.set_auto_open_ports(&pau.id(), true).unwrap();
    let (kept, closed) = (
        echo_server(Ipv4Addr::LOCALHOST).await,
        echo_server(Ipv4Addr::LOCALHOST).await,
    );
    share_ports(&pau, &max, [kept, closed]);
    let opened = |max: &Node, pau: &EndpointId, port| {
        advertised(max, pau, port).is_some_and(|local| local.is_some())
    };
    eventually("both opened", || {
        opened(&max, &pau.id(), kept) && opened(&max, &pau.id(), closed)
    })
    .await;

    let local = advertised(&max, &pau.id(), closed).unwrap().unwrap();
    assert!(max.close_tunnel(&pau.id(), closed).unwrap());
    assert!(
        !max.close_tunnel(&pau.id(), closed).unwrap(),
        "already closed"
    );
    assert_eq!(advertised(&max, &pau.id(), closed), Some(None));
    refused(local).await;
    // Any change runs the auto-opener again; a closed port stays closed.
    max.set_display_name("Max!").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(advertised(&max, &pau.id(), closed), Some(None));
    let mut announced_ports = announced(&mut events, &pau.id());
    announced_ports.sort_unstable();
    let mut expected = vec![kept, closed];
    expected.sort_unstable();
    assert_eq!(announced_ports, expected, "each announced once");

    // Pau restarts: Max reopens what was open, and announces nothing anew.
    let pau = restart(&max, pau).await;
    eventually("reopened after reconnect", || opened(&max, &pau.id(), kept)).await;
    let local = advertised(&max, &pau.id(), kept).unwrap().unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"back").await);
    assert_eq!(
        advertised(&max, &pau.id(), closed),
        Some(None),
        "still closed"
    );
    assert!(announced(&mut events, &pau.id()).is_empty());

    // Shared anew (withdrawn first): opens and is announced again.
    share_ports(&pau, &max, [kept]);
    eventually("withdrawn", || {
        advertised(&max, &pau.id(), closed).is_none()
    })
    .await;
    share_ports(&pau, &max, [kept, closed]);
    eventually("reopened when shared anew", || {
        opened(&max, &pau.id(), closed)
    })
    .await;
    assert_eq!(announced(&mut events, &pau.id()), [closed]);
}

#[tokio::test]
async fn auto_open_takes_at_most_64_ports_and_never_mirrors_privileged_ones() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    max.set_auto_open_ports(&pau.id(), true).unwrap();
    share_ports(&pau, &max, (80..).step_by(500).take(100));
    eventually("64 ports opened", || {
        max.friend(&pau.id()).is_some_and(|friend| {
            friend.shared_ports.len() == 64
                && friend
                    .shared_ports
                    .iter()
                    .all(|shared| shared.local_port.is_some())
        })
    })
    .await;
    let local = advertised(&max, &pau.id(), 80).unwrap().unwrap();
    assert!(local >= 1024, "port 80 mirrored as {local}");
}

#[tokio::test]
async fn closes_a_tunnel_on_request() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let dev_server = echo_server(Ipv4Addr::LOCALHOST).await;
    share_ports(&pau, &max, [dev_server]);
    let local = open(&max, &pau, dev_server).await;
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"open").await);

    assert!(max.close_tunnel(&pau.id(), dev_server).unwrap());
    assert_eq!(advertised(&max, &pau.id(), dev_server), Some(None));
    assert!(ends(&mut socket).await, "open connection ends");
    refused(local).await;
    assert!(!max.close_tunnel(&pau.id(), dev_server).unwrap());
    assert!(
        max.close_tunnel(&max.id(), dev_server).is_err(),
        "not a friend"
    );
    // Opens again on request.
    let again = max.open_tunnel(&pau.id(), dev_server).await.unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, again))
        .await
        .unwrap();
    assert!(echoes(&mut socket, b"again").await);
}

#[tokio::test]
async fn lists_dev_servers_with_whether_a_friend_gets_them() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let mut events = pau.events();
    let (dev_server, by_hand) = (5173, 7777);
    let mut policy = SharePolicy {
        share: Share {
            projects: [(DEV_PROJECT.to_owned(), ProjectShare::default())].into(),
            extra_ports: [by_hand].into(),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    pau.set_share_policy(&max.id(), policy.clone()).unwrap();
    pau.host.discover(dev_server);
    pau.host.discover(by_hand);
    eventually("host change reported", || {
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| event == NodeEvent::Host)
    })
    .await;
    let listed = |pau: &Node| -> Vec<(u16, DevServerSharing)> {
        pau.friend(&max.id())
            .unwrap()
            .dev_servers
            .iter()
            .map(|server| (server.port.port, server.sharing))
            .collect()
    };
    assert_eq!(
        listed(&pau),
        [(dev_server, DevServerSharing::Withheld)],
        "the one shared by hand is reachable"
    );

    policy.share.share_dev_servers = true;
    pau.set_share_policy(&max.id(), policy.clone()).unwrap();
    assert_eq!(listed(&pau), [(dev_server, DevServerSharing::Shared)]);
    policy.share.excluded_ports = [dev_server].into();
    pau.set_share_policy(&max.id(), policy.clone()).unwrap();
    assert_eq!(listed(&pau), [(dev_server, DevServerSharing::Excluded)]);
    policy.share.share_dev_servers = false;
    policy.paused = true;
    pau.set_share_policy(&max.id(), policy).unwrap();
    assert!(listed(&pau).is_empty(), "paused");
}

#[tokio::test]
async fn host_denies_ports_it_does_not_share() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let dev_server = echo_server(Ipv4Addr::LOCALHOST).await;
    let response = ask(&max, &pau, dev_server).await;
    assert!(
        matches!(response, TunnelResponse::Denied { .. }),
        "{response:?}"
    );
}

/// A friend holds at most 128 tunnels open on one connection; one more is refused until one
/// ends.
#[tokio::test]
async fn host_caps_tunnels_per_connection() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let peer = max.peer(&pau.id()).unwrap();
    let mut held = Vec::new();
    for _ in 0..128 {
        let (mut send, recv) = peer.open_bi(Alpn::Tunnel).await.unwrap();
        // Half a frame header: the host waits for the rest, holding the tunnel open.
        send.write_all(&[0, 0]).await.unwrap();
        held.push((send, recv));
    }
    assert!(
        try_ask(&max, &pau, 1).await.is_err(),
        "one over the cap refused"
    );
    held.pop();
    for _ in 0..100 {
        if let Ok(response) = try_ask(&max, &pau, 1).await {
            assert!(matches!(response, TunnelResponse::Denied { .. }));
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never accepted a tunnel again");
}

/// Even when the host would allow them, a node's own guest tunnels, guest proxies and T3 Code
/// server are never offered or tunnelled to.
#[tokio::test]
async fn host_refuses_its_own_ports() {
    let (pau, max, lisa) = (node("Pau").await, node("Max").await, node("Lisa").await);
    befriend(&pau, &max).await;
    befriend(&pau, &lisa).await;

    // Pau's tunnel into Lisa's dev server, and Pau's guest proxy for Lisa's environment.
    let lisas_server = echo_server(Ipv4Addr::LOCALHOST).await;
    share_ports(&lisa, &pau, [lisas_server]);
    let tunnel = open(&pau, &lisa, lisas_server).await;
    eventually("guest proxy bound", || {
        pau.friend(&lisa.id())
            .is_some_and(|friend| friend.guest_port.is_some())
    })
    .await;
    let proxy = pau.friend(&lisa.id()).unwrap().guest_port.unwrap();
    let t3 = common::T3_PORT;

    let dev_server = echo_server(Ipv4Addr::LOCALHOST).await;
    share_ports(&pau, &max, [tunnel, proxy, t3, dev_server]);
    for port in [tunnel, proxy, t3] {
        match ask(&max, &pau, port).await {
            TunnelResponse::Denied { reason } => assert!(reason.contains("not shared"), "{reason}"),
            TunnelResponse::Open => panic!("tunnelled to own port {port}"),
        }
    }
    eventually("the dev server advertised", || {
        advertised(&max, &pau.id(), dev_server).is_some()
    })
    .await;
    for port in [tunnel, proxy, t3] {
        assert!(
            advertised(&max, &pau.id(), port).is_none(),
            "offered {port}"
        );
    }
}

#[tokio::test]
async fn t3_streams_reach_the_host() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let peer = max.peer(&pau.id()).unwrap();

    let (mut send, mut recv) = peer.open_t3().await.unwrap();
    let request = T3Request::Http {
        method: "GET".into(),
        path_and_query: "/.well-known/t3/environment".into(),
        headers: vec![],
    };
    write_frame(&mut send, &request).await.unwrap();
    send.finish().unwrap();
    let response: T3Response = read_frame(&mut recv).await.unwrap();
    assert!(
        matches!(response, T3Response::Http { status: 503, .. }),
        "{response:?}"
    );
    let body = recv.read_to_end(1 << 16).await.unwrap();
    assert!(!body.is_empty());
}
