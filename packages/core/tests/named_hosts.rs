//! A friend's tunnelled server answers to its name, `<project>.<friend>.localhost`, on the
//! port it got here. Names are resolved by hand (no system DNS in tests), as browsers do.

mod common;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use axum::Router;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::http::HeaderMap;
use axum::routing::get;
use common::{DEV_PROJECT, befriend, eventually, node, restart};
use coop_core::store::{ProjectShare, Share, SharePolicy};
use coop_core::{EndpointId, Node, SharedPortView};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};

/// A dev server on IPv4 loopback: `/` answers with the `Host` it was asked for, `/ws` echoes
/// WebSocket text (HMR's transport).
async fn dev_server() -> u16 {
    let app = Router::new()
        .route(
            "/",
            get(|headers: HeaderMap| async move {
                format!("host={}", headers["host"].to_str().unwrap())
            }),
        )
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(Message::Text(text))) = socket.recv().await {
                        if socket.send(Message::Text(text)).await.is_err() {
                            return;
                        }
                    }
                })
            }),
        );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await });
    port
}

fn shared(node: &Node, friend: &EndpointId, port: u16) -> Option<SharedPortView> {
    node.friend(friend)?
        .shared_ports
        .into_iter()
        .find(|shared| shared.shared.port == port)
}

/// Shares dev servers with `guest` and has `host` discover `port` in its project.
fn share_dev_server(host: &common::TestNode, guest: &Node, port: u16) {
    let policy = SharePolicy {
        share: Share {
            projects: [(DEV_PROJECT.to_owned(), ProjectShare::default())].into(),
            share_dev_servers: true,
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    host.set_share_policy(&guest.id(), policy).unwrap();
    host.host.discover(port);
}

/// `GET http://<host>:<port>/` sent to `addr`, as a browser resolving `*.localhost` itself.
async fn get_named(host: &str, addr: SocketAddr) -> String {
    let client = reqwest::Client::builder()
        .resolve(host, addr)
        .build()
        .unwrap();
    let url = format!("http://{host}:{}/", addr.port());
    client.get(url).send().await.unwrap().text().await.unwrap()
}

#[tokio::test]
async fn a_tunnelled_server_answers_to_its_name_on_both_loopbacks() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let port = dev_server().await;
    share_dev_server(&pau, &max, port);
    eventually("dev server listed", || {
        shared(&max, &pau.id(), port).is_some()
    })
    .await;
    let closed = shared(&max, &pau.id(), port).unwrap();
    let host = "game.pau.localhost";
    assert_eq!(closed.named_host.as_deref(), Some(host));
    assert!(
        closed.urls().is_empty(),
        "nothing answers before it is opened"
    );

    let local = max.open_tunnel(&pau.id(), port).await.unwrap();
    // Pau's server holds the port on this machine: the busy case.
    assert_ne!(local, port);
    assert_eq!(
        shared(&max, &pau.id(), port).unwrap().urls(),
        [
            format!("http://{host}:{local}"),
            format!("http://localhost:{local}")
        ]
    );

    let expected = format!("host={host}:{local}");
    let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, local));
    assert_eq!(get_named(host, v4).await, expected);
    if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, local));
        assert_eq!(get_named(host, v6).await, expected, "also on ::1");
    }

    // HMR: a WebSocket upgrade through the name.
    let tcp = TcpStream::connect(v4).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(format!("ws://{host}:{local}/ws"), tcp)
        .await
        .unwrap();
    ws.send("hot update".into()).await.unwrap();
    let echoed = ws.next().await.unwrap().unwrap();
    assert_eq!(echoed.into_text().unwrap().as_str(), "hot update");
}

#[tokio::test]
async fn a_mirrored_port_opens_at_its_name_too() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    // Free here, and nothing needs to answer on Pau's side for the listener to mirror it.
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let policy = SharePolicy {
        share: Share {
            extra_ports: [port].into(),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    pau.set_share_policy(&max.id(), policy).unwrap();
    eventually("port listed", || shared(&max, &pau.id(), port).is_some()).await;
    let local = max.open_tunnel(&pau.id(), port).await.unwrap();
    if local != port {
        return; // Another test took the port in between.
    }
    // Shared by hand: no project, so the friend's name alone.
    assert_eq!(
        shared(&max, &pau.id(), port).unwrap().urls(),
        [
            format!("http://pau.localhost:{port}"),
            format!("http://localhost:{port}")
        ]
    );
}

#[tokio::test]
async fn names_survive_restarts_and_renames() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let port = dev_server().await;
    share_dev_server(&pau, &max, port);
    let named = |max: &Node| shared(max, &pau.id(), port).and_then(|shared| shared.named_host);
    eventually("named", || named(&max).is_some()).await;
    assert_eq!(named(&max).as_deref(), Some("game.pau.localhost"));

    pau.set_display_name("Benjamin").unwrap();
    eventually("renamed", || {
        max.friend(&pau.id()).unwrap().name == "Benjamin"
    })
    .await;
    assert_eq!(named(&max).as_deref(), Some("game.pau.localhost"));

    let max = restart(&pau, max).await;
    pau.host.discover(port);
    eventually("listed again", || named(&max).is_some()).await;
    assert_eq!(named(&max).as_deref(), Some("game.pau.localhost"));
}
