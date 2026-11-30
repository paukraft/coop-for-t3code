//! One friend WebSocket on `/ws`: every text frame both ways goes through a policy
//! [`Session`] judged with the friend's current grant; binary, ping and pong frames are dropped.
//! A grant change other than the friend's own new chats closes the socket (1012) so their T3
//! Code resyncs; so does losing the mirror or the friend's grant, also while a frame is stuck on
//! its way to a friend who stopped reading.
//!
//! Frames are judged one at a time, in order. While one is judged or delivered nothing more is
//! read from T3 Code, and frames from the friend wait for room in their budget
//! ([`Friend::frame`]), so neither side can pile up output here. A friend's frame too large to
//! judge ([`MAX_CLIENT_FRAME_BYTES`]) is not buffered: the policy refuses the request it opens
//! with, from its first bytes.

use std::sync::{Arc, Mutex, PoisonError};

use coop_policy::http::{HttpDecision, decide};
use coop_policy::rpc::{MAX_CLIENT_FRAME_BYTES, OVERSIZED_PREFIX_BYTES};
use coop_policy::{Close, Output, Policy, Session, close_code};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use iroh::endpoint::{RecvStream, SendStream, VarInt};
use tokio::sync::{OwnedSemaphorePermit, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame as UpClose, frame::coding::CloseCode};

use super::friends::Friend;
use super::http::{respond, respond_upstream_error, split_target, unavailable_body};
use super::upstream::Socket;
use super::{HostProxy, grant, now_ms};
use crate::store::State;
use crate::task::AbortOnDrop;
use crate::wire::t3::{
    CloseFrame, T3Response, WsFrame, read_ws_frame_body, read_ws_frame_head, read_ws_frame_prefix,
    write_ws_frame,
};
use crate::wire::write_frame;

/// T3 Code's own server is gone; the friend's client reconnects and finds out.
const UPSTREAM_GONE: Close = Close {
    code: close_code::SERVICE_RESTART,
    reason: "T3 Code went away",
};
/// The friend's grant or the host's mirror is gone, or judging failed.
const UNSHARED: Close = Close {
    code: close_code::SERVICE_RESTART,
    reason: "sharing unavailable",
};
/// The host could not record what the friend created.
const NOT_SAVED: Close = Close {
    code: close_code::INTERNAL_ERROR,
    reason: "host could not save",
};

pub(super) async fn serve(
    proxy: &HostProxy,
    friend: Arc<Friend>,
    path_and_query: &str,
    mut send: SendStream,
    recv: RecvStream,
) {
    // Subscribed before the grant is read, so no change slips past the bridge.
    let mut store = proxy.store.subscribe();
    let Some(grant) = grant::effective(&store.borrow_and_update(), friend.id()) else {
        return respond(&mut send, 503, Some(&unavailable_body())).await;
    };
    let (path, query) = split_target(path_and_query);
    let decision = {
        let minted = friend.clone();
        let (path, query) = (path.to_owned(), query.to_owned());
        proxy
            .judge(grant, move |policy| {
                decide(policy, &minted.minted(), now_ms(), "GET", &path, &query)
            })
            .await
    };
    let (target, split_frames) = match decision {
        Some(HttpDecision::WebSocket {
            target,
            split_frames,
        }) => (target, split_frames),
        Some(HttpDecision::Respond { status, body }) => {
            return respond(&mut send, status, body.as_ref()).await;
        }
        Some(HttpDecision::Forward { .. } | HttpDecision::Mcp) => {
            return respond(&mut send, 400, None).await;
        }
        None => return respond(&mut send, 503, Some(&unavailable_body())).await,
    };
    let upstream = match proxy.upstream.websocket(&target).await {
        Ok(upstream) => upstream,
        Err(error) => return respond_upstream_error(&mut send, error).await,
    };
    let accepted = T3Response::WsAccepted {
        headers: Vec::new(),
    };
    if write_frame(&mut send, &accepted).await.is_err() {
        return;
    }
    let session = Session::new(proxy.identity(friend.id()), split_frames);
    let bridge = Bridge {
        proxy,
        friend,
        session: Arc::new(Mutex::new(session)),
        store,
        send,
    };
    bridge.run(upstream, recv).await;
}

struct Bridge<'a> {
    proxy: &'a HostProxy,
    friend: Arc<Friend>,
    /// Shared with the blocking pool while a frame is judged there; never contended.
    session: Arc<Mutex<Session>>,
    /// Every frame is judged by the grant current here.
    store: watch::Receiver<State>,
    send: SendStream,
}

/// Why the bridge stops, and how each side is told.
enum End {
    /// The friend closed or went away; T3 Code is told the same.
    Friend(Option<CloseFrame>),
    /// T3 Code closed; the friend is told the same.
    Upstream(Option<CloseFrame>),
    /// The proxy closes both.
    Both(Close),
    /// The proxy closes both while a frame to the friend is half written: their stream is reset.
    Cut(Close),
}

/// What the friend sent, as read off their stream.
enum Inbound {
    /// A frame, and the room it takes in their budget until it was judged.
    Frame(WsFrame, OwnedSemaphorePermit),
    /// The first bytes of a text frame too large to judge; the rest was dropped unread.
    Oversized(Vec<u8>),
}

impl Bridge<'_> {
    async fn run(mut self, upstream: Socket, recv: RecvStream) {
        let (mut to_t3, mut from_t3) = upstream.split();
        // Reading a frame is not cancel-safe, so the friend's side is read on its own.
        let (frames_tx, mut frames) = mpsc::channel(1);
        let _reader = AbortOnDrop::spawn(read_frames(recv, self.friend.clone(), frames_tx));
        // T3 resends its server list only when it changed, not when the host's scan did.
        let mut offers = self.proxy.mirror.offers();
        let end = loop {
            let step = tokio::select! {
                inbound = frames.recv() => match inbound {
                    Some(Inbound::Frame(WsFrame::Text(text), budget)) => {
                        self.judge(&mut to_t3, Some(budget), move |session, policy| {
                            session.on_client_frame(policy, &text)
                        })
                        .await
                    }
                    Some(Inbound::Oversized(prefix)) => {
                        self.judge(&mut to_t3, None, move |session, policy| {
                            session.on_oversized_client_frame(policy, &prefix)
                        })
                        .await
                    }
                    Some(Inbound::Frame(WsFrame::Close(close), _)) => Err(End::Friend(close)),
                    Some(Inbound::Frame(_, _)) => Ok(()),
                    None => Err(End::Friend(None)),
                },
                message = from_t3.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        self.judge(&mut to_t3, None, move |session, policy| {
                            session.on_server_frame(policy, &text)
                        })
                        .await
                    }
                    Some(Ok(Message::Close(close))) => {
                        let close = close.map(|close| CloseFrame {
                            code: close.code.into(),
                            reason: close.reason.as_str().to_owned(),
                        });
                        Err(End::Upstream(close))
                    }
                    Some(Ok(_)) => Ok(()),
                    Some(Err(_)) | None => Err(End::Both(UPSTREAM_GONE)),
                },
                Ok(()) = offers.changed() => {
                    self.judge(&mut to_t3, None, |session, policy| session.on_world(policy))
                        .await
                }
                changed = self.store.changed() => match changed {
                    Ok(()) => self.regrant(&mut to_t3).await,
                    Err(_) => Err(End::Both(UNSHARED)),
                },
            };
            if let Err(end) = step {
                break end;
            }
        };
        let cut = matches!(end, End::Cut(_));
        let (to_friend, to_upstream) = match end {
            End::Friend(close) => (None, Some(close)),
            End::Upstream(close) => (Some(close), None),
            End::Both(close) | End::Cut(close) => {
                let close = Some(CloseFrame {
                    code: close.code,
                    reason: close.reason.to_owned(),
                });
                (Some(close.clone()), Some(close))
            }
        };
        if let Some(close) = to_upstream {
            let close = close.map(|close| UpClose {
                code: CloseCode::from(close.code),
                reason: close.reason.into(),
            });
            let _ = to_t3.send(Message::Close(close)).await;
        }
        if cut {
            let _ = self.send.reset(VarInt::from_u32(0));
            return;
        }
        if let Some(close) = to_friend {
            let _ = write_ws_frame(&mut self.send, &WsFrame::Close(close)).await;
        }
        let _ = self.send.finish();
    }

    /// Runs one frame through the session under the current policy and carries out its output.
    async fn judge(
        &mut self,
        to_t3: &mut SplitSink<Socket, Message>,
        budget: Option<OwnedSemaphorePermit>,
        frame: impl FnOnce(&mut Session, &Policy) -> Output + Send + 'static,
    ) -> Result<(), End> {
        let grant = grant::effective(&self.store.borrow_and_update(), self.friend.id())
            .ok_or(End::Both(UNSHARED))?;
        let session = self.session.clone();
        let out = self
            .proxy
            .judge(grant, move |policy| frame(&mut lock(&session), policy))
            .await
            .ok_or(End::Both(UNSHARED))?;
        drop(budget);
        // Effects first: the friend may use what the frames below tell them right away.
        if !self.proxy.apply(&self.friend, &out.events).await {
            return Err(End::Both(NOT_SAVED));
        }
        self.carry_out(to_t3, out).await
    }

    /// The share changed with no frame in flight: closes the socket for it, or tells the friend
    /// what the session has to say about it.
    async fn regrant(&mut self, to_t3: &mut SplitSink<Socket, Message>) -> Result<(), End> {
        let grant = grant::effective(&self.store.borrow_and_update(), self.friend.id())
            .ok_or(End::Both(UNSHARED))?;
        let out = lock(&self.session).on_grant(&grant);
        self.carry_out(to_t3, out).await
    }

    /// Delivers `out`'s frames, then closes if it says so.
    async fn carry_out(
        &mut self,
        to_t3: &mut SplitSink<Socket, Message>,
        out: Output,
    ) -> Result<(), End> {
        let Self {
            friend,
            session,
            store,
            send,
            ..
        } = self;
        let delivered = deliver(to_t3, send, out.upstream, out.client);
        tokio::select! {
            delivered = delivered => delivered?,
            // A friend who stopped reading must not keep a share that changed under them.
            close = closing(store.clone(), friend.id(), session) => return Err(End::Cut(close)),
        }
        match out.close {
            Some(close) => Err(End::Both(close)),
            None => Ok(()),
        }
    }
}

/// Sends a judged frame's output on: to T3 Code, then to the friend.
async fn deliver(
    to_t3: &mut SplitSink<Socket, Message>,
    send: &mut SendStream,
    upstream: Vec<String>,
    client: Vec<String>,
) -> Result<(), End> {
    for frame in upstream {
        if to_t3.send(Message::text(frame)).await.is_err() {
            return Err(End::Both(UPSTREAM_GONE));
        }
    }
    for frame in client {
        if write_ws_frame(send, &WsFrame::Text(frame)).await.is_err() {
            return Err(End::Friend(None));
        }
    }
    Ok(())
}

/// Resolves with the close once the share changes so that the socket must close. It only
/// watches: `store` is the bridge's receiver cloned and the session stays as it is, so once the
/// frames are sent the bridge still acts on a change that closes nothing.
async fn closing(
    mut store: watch::Receiver<State>,
    friend: iroh::EndpointId,
    session: &Mutex<Session>,
) -> Close {
    loop {
        if store.changed().await.is_err() {
            return UNSHARED;
        }
        let Some(grant) = grant::effective(&store.borrow_and_update(), friend) else {
            return UNSHARED;
        };
        if let Some(close) = lock(session).closes_for(&grant) {
            return close;
        }
    }
}

fn lock(session: &Mutex<Session>) -> std::sync::MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Passes the friend's frames on until they end; the channel closing marks the end. A frame is
/// only read once it fits in the friend's budget; one larger than [`MAX_CLIENT_FRAME_BYTES`]
/// never is: of text, only its first bytes, and anything else is dropped (the bridge drops
/// what is not text anyway).
async fn read_frames(mut recv: RecvStream, friend: Arc<Friend>, frames: mpsc::Sender<Inbound>) {
    loop {
        let Ok(Some(head)) = read_ws_frame_head(&mut recv).await else {
            return;
        };
        let inbound = if head.len() > MAX_CLIENT_FRAME_BYTES {
            let Ok(prefix) = read_ws_frame_prefix(&mut recv, head, OVERSIZED_PREFIX_BYTES).await
            else {
                return;
            };
            if !head.is_text() {
                continue;
            }
            Inbound::Oversized(prefix)
        } else {
            let budget = friend.frame(head.len()).await;
            let Ok(frame) = read_ws_frame_body(&mut recv, head).await else {
                return;
            };
            Inbound::Frame(frame, budget)
        };
        let close = matches!(inbound, Inbound::Frame(WsFrame::Close(_), _));
        if frames.send(inbound).await.is_err() || close {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Friend, ThreadId};
    use chrono::Utc;
    use coop_policy::Identity;
    use futures_util::FutureExt;
    use iroh::{EndpointId, SecretKey};

    /// While a frame is sent, chats the friend starts close nothing and are left for the
    /// bridge to act on; any other change after them still closes the socket.
    #[test]
    fn closing_only_watches() {
        type Change = fn(&mut State, EndpointId);
        let cases: [(Change, Close); 2] = [
            (
                |state, id| state.friends.get_mut(&id).unwrap().share.paused = true,
                Close::RESYNC,
            ),
            (|state, id| drop(state.friends.remove(&id)), UNSHARED),
        ];
        for (change, close) in cases {
            let id = SecretKey::generate().public();
            let mut state = State::default();
            state
                .friends
                .insert(id, Friend::new("Max".into(), Utc::now()));
            let (changes, store) = watch::channel(state);
            let mut session = Session::new(Identity::new(b"host", b"friend", "Host"), false);
            session.on_grant(&grant::effective(&store.borrow(), id).unwrap());
            let session = Mutex::new(session);

            let mut closing = std::pin::pin!(closing(store.clone(), id, &session));
            changes.send_modify(|state| {
                let created = &mut state.friends.get_mut(&id).unwrap().created_threads;
                created
                    .entry("p".into())
                    .or_default()
                    .insert(ThreadId::new("mine"));
            });
            assert_eq!(closing.as_mut().now_or_never(), None);
            assert!(store.has_changed().unwrap());

            changes.send_modify(|state| change(state, id));
            assert_eq!(closing.now_or_never(), Some(close));
            assert!(store.has_changed().unwrap());
        }
    }
}
