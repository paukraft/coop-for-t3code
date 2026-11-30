//! WebSockets carried to the friend over `coop/t3/1`, frame by frame, close codes included:
//! T3 Code reads them to tell a closed tab from a socket to reopen.

use std::io;
use std::pin::{Pin, pin};
use std::time::Duration;

use axum::extract::ws::{self, Message, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use coop_policy::close_code;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, Stream, StreamExt, stream};
use iroh::endpoint::{RecvStream, SendStream};
use tokio::sync::watch;
use tokio::time::timeout;

use super::forward::{ANSWER_TIMEOUT, answer, marker, response, target};
use super::{Proxy, unavailable};
use crate::peers::LinkState;
use crate::wire::t3::{
    Access, CloseFrame, T3Request, T3Response, WsFrame, read_ws_frame, write_ws_frame,
};
use crate::wire::write_frame;

/// The most a close frame's reason may hold, in bytes.
const MAX_CLOSE_REASON: usize = 123;
/// How long T3 Code gets to answer a close.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Opens the socket on the friend's side first, so a refusal reaches T3 Code as an HTTP answer.
pub(super) async fn open(
    proxy: &Proxy,
    access: Access,
    upgrade: WebSocketUpgrade,
    parts: &Parts,
) -> Response {
    // Subscribed before the stream opens, so no change of grants or hiding slips past the socket.
    let mut link = proxy.peer.state();
    let granted = grants(&link.borrow_and_update());
    let peer_id = proxy.peer.id();
    let mut store = proxy.store.subscribe();
    let shown = store.borrow_and_update().shown_in_t3(&peer_id);
    let stopped = proxy.stopping.stopped();
    let Ok((mut send, mut recv)) = proxy.peer.open_t3().await else {
        return unavailable();
    };
    let request = T3Request::WsOpen {
        path_and_query: target(&parts.uri),
        headers: vec![marker(access)],
    };
    if write_frame(&mut send, &request).await.is_err() {
        return unavailable();
    }
    match answer(&mut recv, ANSWER_TIMEOUT).await {
        Ok(T3Response::WsAccepted { .. }) => upgrade.on_upgrade(move |socket| async move {
            let regranted = async move {
                let _ = link.wait_for(|link| grants(link) != granted).await;
            };
            let hidden_changed = async move {
                let _ = store
                    .wait_for(|state| state.shown_in_t3(&peer_id) != shown)
                    .await;
            };
            let interrupted = async move {
                tokio::select! {
                    () = regranted => End::Regranted,
                    () = hidden_changed => End::Regranted,
                    () = stopped => End::Stopped,
                }
            };
            bridge(socket, send, recv, interrupted).await;
        }),
        Ok(T3Response::Http { status, headers }) => {
            let _ = send.finish();
            response(status, &headers, recv)
        }
        Err(unanswered) => unanswered.into_response(),
    }
}

/// What the friend grants us, in both vocabularies (a change in either changes what T3 Code
/// may do); `None` while offline.
fn grants(link: &LinkState) -> Option<(Vec<String>, Vec<String>)> {
    let remote = link.remote.as_ref()?;
    Some((remote.scopes.clone(), remote.permissions.clone()))
}

enum End {
    /// T3 Code closed, or went away.
    Client(Option<CloseFrame>),
    /// The friend's side closed, or finished.
    Host(Option<CloseFrame>),
    /// The stream to the friend broke (they went offline, or sent garbage).
    Lost,
    /// What the friend grants changed: T3 Code must resync.
    Regranted,
    /// The proxy stopped.
    Stopped,
}

/// The first way a bridge ended. Both directions stop at their next frame boundary once it is
/// known, so neither stream is left with half a frame before its close.
struct Ending(watch::Sender<Option<End>>);

impl Ending {
    fn new() -> Self {
        Self(watch::Sender::new(None))
    }

    fn end(&self, end: End) {
        self.0.send_if_modified(|first| {
            let unset = first.is_none();
            if unset {
                *first = Some(end);
            }
            unset
        });
    }

    async fn ended(&self) {
        let _ = self.0.subscribe().wait_for(Option::is_some).await;
    }

    fn into_end(self) -> End {
        self.0
            .send_replace(None)
            .expect("a bridge ends only once one side has ended it")
    }
}

/// Passes frames both ways until one side ends or `interrupted` does, then closes the other.
async fn bridge(
    socket: WebSocket,
    mut send: SendStream,
    recv: RecvStream,
    interrupted: impl Future<Output = End>,
) {
    let (mut to_client, mut from_client) = socket.split();
    let ending = Ending::new();
    let from_host = pin!(frames(recv));
    tokio::join!(
        upward(&mut from_client, &mut send, &ending),
        downward(from_host, &mut to_client, &ending),
        async {
            tokio::select! {
                () = ending.ended() => {}
                end = interrupted => ending.end(end),
            }
        },
    );
    let restart = |reason: &str| CloseFrame {
        code: close_code::SERVICE_RESTART,
        reason: reason.into(),
    };
    let going_away = CloseFrame {
        code: close_code::GOING_AWAY,
        reason: "environment closed".into(),
    };
    // `None`: T3 Code closed, and is owed only the reply.
    let (to_host, to_client_close) = match ending.into_end() {
        End::Client(close) => (Some(close), None),
        End::Host(close) => (None, Some(close)),
        End::Lost => (None, Some(Some(restart("friend unreachable")))),
        End::Regranted => (
            Some(Some(restart("access changed"))),
            Some(Some(restart("access changed"))),
        ),
        End::Stopped => (Some(Some(going_away.clone())), Some(Some(going_away))),
    };
    if let Some(close) = to_host {
        let _ = write_ws_frame(&mut send, &WsFrame::Close(close)).await;
    }
    let _ = send.finish();
    match to_client_close {
        Some(close) => {
            close_client(&mut to_client, &mut from_client, close.map(client_close)).await;
        }
        // Flushes the reply to T3 Code's close, which the socket queued when it read it.
        None => {
            let _ = to_client.close().await;
        }
    }
}

/// Closes T3 Code's socket and waits for its answer. Dropped sooner, the connection is reset by
/// whatever T3 Code still sends, and with it T3 Code can lose the close (on Windows).
pub(super) async fn close_client(
    to_client: &mut SplitSink<WebSocket, Message>,
    from_client: &mut SplitStream<WebSocket>,
    close: Option<ws::CloseFrame>,
) {
    let _ = timeout(CLOSE_WAIT, async {
        if to_client.send(Message::Close(close)).await.is_ok() {
            while let Some(Ok(_)) = from_client.next().await {}
        }
    })
    .await;
}

/// T3 Code → friend. Each hop answers its own pings.
async fn upward(from_client: &mut SplitStream<WebSocket>, send: &mut SendStream, ending: &Ending) {
    loop {
        let message = tokio::select! {
            biased;
            () = ending.ended() => return,
            message = from_client.next() => message,
        };
        let frame = match message {
            Some(Ok(Message::Text(text))) => WsFrame::Text(text.as_str().to_owned()),
            Some(Ok(Message::Binary(data))) => WsFrame::Binary(data),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(close))) => {
                return ending.end(End::Client(close.map(|close| CloseFrame {
                    code: close.code,
                    reason: close.reason.as_str().to_owned(),
                })));
            }
            Some(Err(_)) | None => return ending.end(End::Client(None)),
        };
        if write_ws_frame(send, &frame).await.is_err() {
            return ending.end(End::Lost);
        }
    }
}

/// Friend → T3 Code.
async fn downward(
    mut from_host: Pin<&mut impl Stream<Item = io::Result<WsFrame>>>,
    to_client: &mut SplitSink<WebSocket, Message>,
    ending: &Ending,
) {
    loop {
        let frame = tokio::select! {
            biased;
            () = ending.ended() => return,
            frame = from_host.next() => frame,
        };
        let message = match frame {
            Some(Ok(WsFrame::Text(text))) => Message::Text(text.into()),
            Some(Ok(WsFrame::Binary(data))) => Message::Binary(data),
            Some(Ok(WsFrame::Ping(_) | WsFrame::Pong(_))) => continue,
            Some(Ok(WsFrame::Close(close))) => return ending.end(End::Host(close)),
            None => return ending.end(End::Host(None)),
            Some(Err(_)) => return ending.end(End::Lost),
        };
        if to_client.send(message).await.is_err() {
            return ending.end(End::Client(None));
        }
    }
}

/// The friend's frames, read whole: a frame being read when the bridge looks elsewhere is
/// kept, not dropped half-read.
fn frames(recv: RecvStream) -> impl Stream<Item = io::Result<WsFrame>> {
    stream::try_unfold(recv, |mut recv| async move {
        Ok(read_ws_frame(&mut recv).await?.map(|frame| (frame, recv)))
    })
}

/// A close as T3 Code may receive it: a code a peer may send (RFC 6455 §7.4), and a reason
/// that fits a close frame.
fn client_close(close: CloseFrame) -> ws::CloseFrame {
    let code = match close.code {
        1000..=1003 | 1007..=1014 | 3000..=4999 => close.code,
        _ => close_code::INTERNAL_ERROR,
    };
    let mut end = close.reason.len().min(MAX_CLOSE_REASON);
    while !close.reason.is_char_boundary(end) {
        end -= 1;
    }
    ws::CloseFrame {
        code,
        reason: close.reason[..end].into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friend_closes_are_made_sendable() {
        let close = |code, reason: &str| {
            let close = client_close(CloseFrame {
                code,
                reason: reason.into(),
            });
            (close.code, close.reason.to_string())
        };
        assert_eq!(close(4001, "bye"), (4001, "bye".into()));
        assert_eq!(close(1012, ""), (1012, "".into()));
        for reserved in [0, 999, 1004, 1005, 1006, 1015, 2999, 5000] {
            assert_eq!(
                close(reserved, "x").0,
                close_code::INTERNAL_ERROR,
                "{reserved}"
            );
        }
        let long = "é".repeat(100);
        let (_, reason) = close(1000, &long);
        assert!(reason.len() <= MAX_CLOSE_REASON && long.starts_with(&reason));
        assert_eq!(reason.len(), 122);
    }
}
