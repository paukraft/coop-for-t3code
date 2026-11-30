//! Asking someone by their code, to be friends or to join a session, the asker's side: one request at
//! a time ([`Joining`]), held on its `coop/pair/1` connection for as long as it waits.
//!
//! The host answers once its app holds the request (or at once: I have what I ask for already, or
//! the session is not running); from then on it is mine to follow until the host decides, I cancel (closing
//! the connection withdraws it there), the connection is lost, or the wait times out. What it
//! ended as stays until dismissed or replaced by the next request, which withdraws it if it
//! still waits. Accepted, the host is a friend (persisted here as the answer arrives), and by a
//! session's code I am a member of it, which its control state then shows.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use iroh::EndpointId;
use iroh::endpoint::{Connection, ConnectionError, RecvStream};
use serde::Serialize;
use tokio::sync::broadcast;
use tokio::time::timeout;

use crate::node::{MAX_SESSION_NAME_CHARS, NodeEvent};
use crate::pair::{PAIR_TIMEOUT, RedeemError, befriend, clean_name, clean_text};
use crate::store::{State, Store};
use crate::task::AbortOnDrop;
use crate::transport::{Transport, close, code};
use crate::wire::pair::{
    Commitment, Invite, JoinReveal, Nonce, PairRequest, PairResponse, check_number,
};
use crate::wire::{PAIR_ALPN, read_frame, write_frame};

/// How long a request waits for the host at most.
pub(crate) const JOIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// My request by someone's code, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Joining {
    pub host: EndpointId,
    /// The host's name as their app gives it (cleaned).
    pub host_name: String,
    /// The host as my friend: if they are one already, and once they accepted.
    pub friend: Option<EndpointId>,
    /// The session I ask to join, by its name as the host's app gives it (cleaned, at most 64
    /// characters); `None`: I ask to be friends.
    pub session_name: Option<String>,
    /// The 4 digits the host sees beside my name; `None` when they know me as a friend.
    pub check: Option<String>,
    pub since: DateTime<Utc>,
    pub status: JoinStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JoinStatus {
    Waiting,
    /// The host is a friend now, and I am a member of the session I asked for.
    Accepted,
    /// The host said no, or the code ended while I waited (see [`RedeemError::CodeGone`]).
    Declined,
    /// The session is ended (or stopped while I waited), and the host does not know me.
    NotRunning,
    /// No answer within [`JOIN_TIMEOUT`].
    TimedOut,
    /// The connection was lost, or the host's app answered nothing it should.
    Unreachable,
}

/// The one request, if any.
pub(crate) struct Joins {
    store: Store,
    events: broadcast::Sender<NodeEvent>,
    timeout: Duration,
    current: Mutex<Option<Current>>,
    tickets: AtomicU64,
}

struct Current {
    /// Tells this request from a later one, so its wait only ever updates itself.
    ticket: u64,
    joining: Joining,
    /// The wait for the host's answer, with its connection; dropping it withdraws the request.
    _wait: Option<AbortOnDrop>,
}

impl Joins {
    pub(crate) fn new(
        store: Store,
        events: broadcast::Sender<NodeEvent>,
        timeout: Duration,
    ) -> Self {
        Self {
            store,
            events,
            timeout,
            current: Mutex::default(),
            tickets: AtomicU64::new(0),
        }
    }

    pub(crate) fn get(&self) -> Option<Joining> {
        let current = self.current.lock().unwrap();
        current.as_ref().map(|current| current.joining.clone())
    }

    /// Stops asking, or dismisses what it ended as; `false` if there was nothing.
    pub(crate) fn cancel(&self) -> bool {
        let dropped = self.current.lock().unwrap().take();
        let was = dropped.is_some();
        drop(dropped);
        if was {
            let _ = self.events.send(NodeEvent::Joining);
        }
        was
    }

    /// Asks the host of `invite` for what it is for; returns once their app answered: it holds
    /// the request (which [`Self::get`] then follows), I have it at once, or the session is not
    /// running. It replaces my earlier request, withdrawing it if it still
    /// waits. Fails as the host refuses it ([`RedeemError::CodeGone`], [`RedeemError::Busy`]) or
    /// cannot be reached; the earlier request stays then.
    pub(crate) async fn ask(
        self: &Arc<Self>,
        transport: &Transport,
        invite: Invite,
    ) -> anyhow::Result<Joining> {
        let host = invite.endpoint_id;
        let ticket = self.tickets.fetch_add(1, Ordering::Relaxed);
        let value = Nonce::random();
        let request = PairRequest {
            nonce: invite.nonce.clone(),
            name: self.store.read(|state| state.display_name.clone()),
            commit: Commitment::to(&value),
        };
        let session_name = |name: &str| {
            invite
                .is_session_code()
                .then(|| clean_text(name, MAX_SESSION_NAME_CHARS))
        };
        // Not a friend, or not yet, so not tracked for cutting.
        let answered = match transport.dial(host, PAIR_ALPN).await {
            Ok(conn) => match exchange(&conn, &request, &value).await {
                Ok(answered) => Ok((conn, answered)),
                Err(error) => Err((conn.close_reason(), error)),
            },
            Err(error) => {
                let closed = error
                    .chain()
                    .find_map(|e| e.downcast_ref::<ConnectionError>())
                    .cloned();
                Err((closed, error))
            }
        };
        let (conn, (first, recv, host_value)) = match answered {
            Ok(answered) => answered,
            // Turned away at the door: nothing of theirs is open to strangers now, so the
            // invite is gone, or the session is not running (or gone), named as the code named it.
            Err((closed, _)) if turned_away(closed.as_ref()) => {
                if !invite.is_session_code() {
                    return Err(RedeemError::CodeGone.into());
                }
                let joining = Joining {
                    host,
                    host_name: clean_name(&invite.name),
                    friend: None,
                    session_name: session_name(&invite.session),
                    check: None,
                    since: Utc::now(),
                    status: JoinStatus::NotRunning,
                };
                return Ok(self.install(ticket, joining, None));
            }
            Err((_, error)) => return Err(RedeemError::Unreachable(error).into()),
        };
        let (status, name, session) = match first {
            PairResponse::Waiting { name, session, .. } => (JoinStatus::Waiting, name, session),
            PairResponse::Accepted { name, session } => {
                self.store.update(|state| take_host(state, host, &name))?;
                (JoinStatus::Accepted, name, session)
            }
            PairResponse::NotRunning { name, session } => (JoinStatus::NotRunning, name, session),
            PairResponse::Rejected { .. } => return Err(RedeemError::CodeGone.into()),
            PairResponse::Busy => return Err(RedeemError::Busy.into()),
            other => {
                let error = anyhow::anyhow!("unexpected answer {other:?}");
                return Err(RedeemError::Unreachable(error).into());
            }
        };
        let me = transport.id();
        let joining = Joining {
            host,
            host_name: clean_name(&name),
            friend: self
                .store
                .read(|state| state.is_friend(&host))
                .then_some(host),
            session_name: session_name(&session),
            check: host_value
                .map(|host_value| check_number(&invite.nonce, &host, &me, &value, &host_value)),
            since: Utc::now(),
            status,
        };
        let wait = (status == JoinStatus::Waiting).then_some((conn, recv));
        Ok(self.install(ticket, joining, wait))
    }

    /// Makes `joining` (request `ticket`, waiting for the host's answer on `wait`) the request,
    /// replacing any earlier one.
    fn install(
        self: &Arc<Self>,
        ticket: u64,
        joining: Joining,
        wait: Option<(Connection, RecvStream)>,
    ) -> Joining {
        let mut current = self.current.lock().unwrap();
        // Spawned under the lock: however soon the answer comes, it finds this request.
        let wait =
            wait.map(|(conn, recv)| AbortOnDrop::spawn(self.clone().wait(ticket, conn, recv)));
        let replaced = current.replace(Current {
            ticket,
            joining: joining.clone(),
            _wait: wait,
        });
        drop(current);
        // Withdrawn there as it drops, outside the lock.
        drop(replaced);
        let _ = self.events.send(NodeEvent::Joining);
        joining
    }

    /// Waits for the host's decision on request `ticket`.
    async fn wait(self: Arc<Self>, ticket: u64, conn: Connection, mut recv: RecvStream) {
        let host = conn.remote_id();
        let status = tokio::select! {
            answer = read_frame::<PairResponse>(&mut recv) => match answer {
                Ok(PairResponse::Accepted { name, .. }) => {
                    let befriended = self.store.update(|state| take_host(state, host, &name));
                    match befriended {
                        Ok(()) => JoinStatus::Accepted,
                        Err(error) => {
                            tracing::warn!("saving the host as a friend: {error:#}");
                            JoinStatus::Unreachable
                        }
                    }
                }
                Ok(PairResponse::Declined) => JoinStatus::Declined,
                Ok(PairResponse::NotRunning { .. }) => JoinStatus::NotRunning,
                Ok(_) | Err(_) => JoinStatus::Unreachable,
            },
            () = tokio::time::sleep(self.timeout) => JoinStatus::TimedOut,
        };
        conn.close(code(close::DONE), b"answered");
        let mut current = self.current.lock().unwrap();
        let Some(current) = current.as_mut().filter(|current| current.ticket == ticket) else {
            return;
        };
        current.joining.status = status;
        if status == JoinStatus::Accepted {
            current.joining.friend = Some(host);
        }
        let _ = self.events.send(NodeEvent::Joining);
    }
}

/// Records `host`, named `name`, who accepted me: befriended, and shown again ("Show in T3
/// Code" on), as accepting their invitation to a session does.
fn take_host(state: &mut State, host: EndpointId, name: &str) {
    befriend(state, host, clean_name(name), Utc::now());
    if let Some(friend) = state.friends.get_mut(&host) {
        friend.guest.hidden = false;
    }
}

/// Sends `request`, committed to `value`, and reads the host's answer, revealing `value` after
/// the host's challenge (`crate::wire::pair`): the answer, the stream for the next, and the
/// host's value if it challenged.
async fn exchange(
    conn: &Connection,
    request: &PairRequest,
    value: &Nonce,
) -> anyhow::Result<(PairResponse, RecvStream, Option<Nonce>)> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_frame(&mut send, request).await?;
    let first = timeout(PAIR_TIMEOUT, read_frame(&mut recv)).await??;
    let PairResponse::Challenge { value: host_value } = first else {
        send.finish()?;
        return Ok((first, recv, None));
    };
    // Ours only now that theirs came, which our commitment preceded.
    let reveal = JoinReveal {
        value: value.clone(),
    };
    write_frame(&mut send, &reveal).await?;
    send.finish()?;
    let answer = timeout(PAIR_TIMEOUT, read_frame(&mut recv)).await??;
    Ok((answer, recv, Some(host_value)))
}

/// Whether the host closed the connection at its door: nothing of theirs is open to strangers.
fn turned_away(closed: Option<&ConnectionError>) -> bool {
    matches!(
        closed,
        Some(ConnectionError::ApplicationClosed(close))
            if close.error_code == code(close::NOT_FRIEND)
    )
}
