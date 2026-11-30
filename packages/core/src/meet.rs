//! Short codes: `K7QM-2XPD` leads to the full invite, or to a session's code,
//! without any server of ours.
//!
//! The code is an 8-character hash (40 bits, [`ShortCode::of`]) of the full invite it leads to:
//! the inviter's endpoint id and the random 256-bit secret. The inviter stretches the code with
//! Argon2id into an endpoint key and an access secret, and runs a second iroh endpoint with that
//! key, published like the node's own (n0 relay + pkarr/DNS, mDNS). The invitee stretches the
//! typed code alike, dials the endpoint by its id and sends the access secret; the inviter
//! answers with the full invite, which the invitee checks against the code and then takes on
//! `coop/pair/1` as if pasted. The full link keeps working beside the code.
//!
//! # Threat model
//!
//! - **The meeting id is not secret.** It travels in clear where iroh addresses endpoints (TLS
//!   server name, relay frames), is broadcast over mDNS on the local network and is published
//!   to n0's pkarr server. Reaching the endpoint therefore proves nothing: the invitee must
//!   also send the access secret, the other half of the Argon2id output. QUIC proves to the
//!   invitee that it reached a holder of the code's key, so the secret only goes to one.
//! - **Online guessing** cannot target an invite: a wrong code derives another id, which nobody
//!   serves. An attacker can only sweep all codes: each guess costs an Argon2id run (128 MiB)
//!   plus a lookup at n0, and hits with probability (open codes worldwide) / 2^40. With a
//!   thousand codes open at once that is about 10^9 guesses per hit, for a request its owner
//!   can decline.
//! - **Attempts at the endpoint** (from someone who saw its id, which is public) guess nothing:
//!   the access secret is 256 bits. So they are refused and not counted: blocking a code after
//!   some would let anyone who saw its id switch it off. At most [`MAX_MEETING`] are served at
//!   once and each gets [`MEET_TIMEOUT`].
//! - **Offline guessing** against an observed id (same Wi-Fi, an n0 operator) needs 2^40
//!   Argon2id runs: some 35 GPU-years at ~1000 runs/s per GPU, so a hundred GPUs find it within
//!   the code's [`SHORT_CODE_TTL`] of an hour with probability ~3·10^-4. The TTL bounds this
//!   attack, which is why it is an hour and not the link's 24 h; 7 characters (35 bits) would
//!   give that same attacker 1 %, so 8 is the shortest length that holds.
//! - **Whoever holds the code holds the meeting's key**, and can answer there too: race the
//!   inviter, or answer first so the inviter sees a collision and gives the code up. That
//!   proves nothing, though: the invitee takes only an answer the typed code is
//!   [`ShortCode::of`] (else [`RedeemError::Mismatch`]), and making an answer that names
//!   another endpoint, or another secret, fit the code takes some 2^40 Argon2id runs, the cost
//!   of offline guessing. So the worst they do is keep the code from working; the link works,
//!   and the invitee only ever dials the endpoint the code was made for, which QUIC
//!   authenticates. A code made by an app from before codes were bound fits nothing: the new
//!   app refuses it like a forged answer, and takes that app's link.
//! - **A correct guess or a leaked code** yields the full invite, which lets its holder ask and
//!   nothing more: the host sees who asks (a friend by their key; anyone else by name, with a
//!   check number) and decides (`crate::knock`). So the code is handed to everyone who brings
//!   it: an impostor who is first keeps nobody out. An invite is used up by whoever the host
//!   accepts.
//! - **What the pkarr record reveals** to anyone holding the code: the inviter's home relay
//!   (the record is relay-only, no IP addresses), and, once connected, what any iroh peer
//!   learns (addresses for a direct path). That is no more than the full invite already
//!   gives, which the code leads to anyway.
//! - **Something already answering at the code's endpoint** is either another inviter's code
//!   that is the same (~(open codes)/2^40 per code) or someone holding the code and interfering.
//!   Before publishing, the inviter looks the id up and gives the code up if something answers
//!   there ([`ShortCodeStatus::Collision`]); a record nothing answers to is its own from before
//!   (a session's code started again, once its own previous meeting has closed). Either way
//!   an invitee who reaches the other one refuses what it answers (above).
//!
//! The meeting lives in memory only: until the invite is redeemed, cancelled or expires, the
//! code's hour is up, or the app quits.
//!
//! # A session's code
//!
//! A session's short code is derived once from its secret and this node's id ([`ShortCode::of`])
//! and kept with it, so its meeting runs whenever the session is live, for as long as it is,
//! and leads to the session's code. Its iroh endpoint republishes its record every
//! few minutes and whenever its addresses change, so the code stays findable however long the
//! session runs. What differs from an invite's:
//!
//! - **Offline guessing** has no hour to stop it: someone who observed the meeting's id can
//!   sweep the 2^40 codes in months on a hundred GPUs. That yields the same as a leak, a
//!   request, which is why it is acceptable; a new code ends it.
//! - **A collision is a signal.** By chance it is all but impossible, so it most likely means
//!   someone who holds the code answers there; they cannot answer in its name (above), only
//!   keep it from working. The code stays given up (`collision`) until the host asks for a new
//!   one, or starts the session again (which checks once more); it is not replaced by itself,
//!   which would invalidate the code everyone was given on an attacker's say. The link keeps
//!   working meanwhile.
//! - **Linkability:** the meeting id is the same on every start until the code changes, so
//!   whoever saw it can tell when that session is live again.

use std::collections::HashMap;
use std::pin::pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt;
use iroh::address_lookup::{AddressLookup, PkarrResolver};
use iroh::endpoint::{Connection, Incoming};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, broadcast, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, timeout};

use crate::node::NodeEvent;
use crate::pair::RedeemError;
use crate::store::Store;
use crate::transport::{Transport, close, code};
use crate::wire::meet::{Access, MeetRefusal, MeetRequest, MeetResponse, ShortCode};
use crate::wire::pair::Invite;
use crate::wire::{MEET_ALPN, read_frame, write_frame};

/// How long a short code works at most (see the threat model).
pub(crate) const SHORT_CODE_TTL: TimeDelta = TimeDelta::hours(1);
/// Meeting connections served at once; more are turned away.
const MAX_MEETING: usize = 2;
/// How long one meeting may take, from the handshake to the answer.
const MEET_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the invitee keeps looking for the meeting endpoint. It is found some 4 s after the
/// code was created (measured: Argon2id 0.2 s, relay and publish 3.5 s).
const LOOKUP_WINDOW: Duration = Duration::from_secs(15);
/// How often the inviter checks whether its code is published yet; after
/// [`PUBLISH_PATIENCE`] it reports it unpublished and checks every [`PUBLISH_RECHECK`].
const PUBLISH_CHECK: Duration = Duration::from_millis(250);
const PUBLISH_PATIENCE: Duration = Duration::from_secs(15);
const PUBLISH_RECHECK: Duration = Duration::from_secs(5);
/// Longest wait for one pkarr lookup.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a short code stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ShortCodeStatus {
    /// Being stretched, and its endpoint started and published.
    Starting,
    /// Published: whoever types the code finds it.
    Ready,
    /// Not published after a while, most likely for want of internet: found on the local
    /// network only, until it is.
    Unpublished,
    /// An invite's, whose hour is up; the full link still works.
    Expired,
    /// Someone else's open code is the same: an invite's is given up, a session's needs a new
    /// code.
    Collision,
    /// Its endpoint could not start.
    Failed,
}

/// An open invite's short code (not the code itself).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortCodeView {
    pub status: ShortCodeStatus,
    pub expires_at: DateTime<Utc>,
}

/// What a meeting hands out: an open invite, or a live session's code (by id).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum MeetFor {
    Invite(String),
    Session(String),
}

/// Inviter side: the meeting of every open invite with a short code and of every live session.
pub(crate) struct Meets {
    transport: Arc<Transport>,
    store: Store,
    events: broadcast::Sender<NodeEvent>,
    runtime: Handle,
    open: Mutex<HashMap<MeetFor, Meet>>,
    /// Meetings stopped but perhaps not closed yet, by what they were for: one for the same
    /// waits for it, or it would see its own endpoint as a collision.
    closing: Mutex<HashMap<MeetFor, JoinHandle<()>>>,
}

struct Meet {
    code: ShortCode,
    shared: Arc<Shared>,
    /// Dropping it stops the meeting.
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

/// What a meeting's task shares with its handle.
struct Shared {
    status: Mutex<ShortCodeStatus>,
    endpoint: OnceLock<Endpoint>,
    events: broadcast::Sender<NodeEvent>,
    /// What tells the UI that the status changed.
    event: NodeEvent,
}

impl Shared {
    /// Applies `change` to the status, telling the UI if that changed it.
    fn update(&self, change: impl FnOnce(ShortCodeStatus) -> ShortCodeStatus) {
        let mut status = self.status.lock().unwrap();
        let new = change(*status);
        if new != *status {
            *status = new;
            let _ = self.events.send(self.event.clone());
        }
    }

    fn set(&self, status: ShortCodeStatus) {
        self.update(|_| status);
    }
}

impl Meets {
    /// Must be called on the runtime meetings are to run on.
    pub(crate) fn new(
        transport: Arc<Transport>,
        store: Store,
        events: broadcast::Sender<NodeEvent>,
    ) -> Self {
        Self {
            transport,
            store,
            events,
            runtime: Handle::current(),
            open: Mutex::default(),
            closing: Mutex::default(),
        }
    }

    /// Starts a meeting handing `invite` (stored as `id`) to whoever brings `code`, its
    /// [`ShortCode::of`], until `expires_at` at the latest.
    pub(crate) fn open_invite(
        &self,
        id: &str,
        invite: Invite,
        code: ShortCode,
        expires_at: DateTime<Utc>,
    ) {
        let mut open = self.open.lock().unwrap();
        let of = MeetFor::Invite(id.to_owned());
        self.open(&mut open, of, code, invite, Some(expires_at));
    }

    fn open(
        &self,
        open: &mut HashMap<MeetFor, Meet>,
        of: MeetFor,
        code: ShortCode,
        invite: Invite,
        expires_at: Option<DateTime<Utc>>,
    ) {
        let shared = Arc::new(Shared {
            status: Mutex::new(ShortCodeStatus::Starting),
            endpoint: OnceLock::new(),
            events: self.events.clone(),
            event: match of {
                MeetFor::Invite(_) => NodeEvent::Invites,
                MeetFor::Session(_) => NodeEvent::Sessions,
            },
        });
        let meeting = Meeting {
            transport: self.transport.clone(),
            code: code.clone(),
            invite,
            shared: shared.clone(),
        };
        let (stop, stopped) = oneshot::channel();
        let before = self.closing.lock().unwrap().remove(&of);
        let task = self.runtime.spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            meeting.run(expires_at, stopped).await;
        });
        let meet = Meet {
            code,
            shared,
            stop,
            task,
        };
        open.insert(of, meet);
    }

    /// Stops the meetings of invites no longer open (redeemed, cancelled, expired) and of
    /// sessions no longer live, and runs one for every live session with its current code.
    pub(crate) fn sync(&self) {
        let mut open = self.open.lock().unwrap();
        // Read under the lock: an invite opened meanwhile is in the store before its meeting.
        let now = Utc::now();
        let (open_invites, sessions) = self.store.read(|state| {
            let open_invites: Vec<MeetFor> = state
                .invites
                .iter()
                .filter(|invite| invite.is_open(now))
                .map(|invite| MeetFor::Invite(invite.id.clone()))
                .collect();
            let sessions: HashMap<MeetFor, (ShortCode, Invite)> = state
                .sessions
                .iter()
                .filter(|(_, session)| session.is_live())
                .map(|(id, session)| {
                    let invite = session.invite(self.transport.id(), &state.display_name);
                    (MeetFor::Session(id.clone()), (session.code.clone(), invite))
                })
                .collect();
            (open_invites, sessions)
        });
        let ended: Vec<MeetFor> = open
            .iter()
            .filter(|(of, meet)| match of {
                MeetFor::Invite(_) => !open_invites.contains(of),
                MeetFor::Session(_) => sessions.get(of).is_none_or(|(code, _)| *code != meet.code),
            })
            .map(|(of, _)| of.clone())
            .collect();
        let mut closing = self.closing.lock().unwrap();
        closing.retain(|_, task| !task.is_finished());
        for of in ended {
            // Dropping its `stop` stops it; its task closes the endpoint.
            let meet = open.remove(&of).expect("open");
            closing.insert(of, meet.task);
        }
        drop(closing);
        for (of, (code, invite)) in sessions {
            if !open.contains_key(&of) {
                self.open(&mut open, of, code, invite, None);
            }
        }
    }

    /// Where the short code of `of` stands, while its meeting runs or after it ended by itself.
    pub(crate) fn status(&self, of: &MeetFor) -> Option<ShortCodeStatus> {
        let open = self.open.lock().unwrap();
        Some(*open.get(of)?.shared.status.lock().unwrap())
    }

    /// Why `code` is not mine to take, if it is one of this node's own: any session's, or an
    /// open invite's.
    pub(crate) fn own(&self, code: &ShortCode) -> Option<RedeemError> {
        let session = self
            .store
            .read(|state| state.sessions.values().any(|session| session.code == *code));
        let open = self.open.lock().unwrap();
        if session {
            Some(RedeemError::OwnSession)
        } else if open.values().any(|meet| meet.code == *code) {
            Some(RedeemError::OwnInvite)
        } else {
            None
        }
    }

    /// Where the meeting of `of` answers, once it does.
    pub(crate) fn addr(&self, of: &MeetFor) -> Option<EndpointAddr> {
        let open = self.open.lock().unwrap();
        open.get(of)?.shared.endpoint.get().map(Endpoint::addr)
    }

    /// Stops every meeting and waits until their endpoints closed.
    pub(crate) async fn close(&self) {
        let meets: Vec<Meet> = self
            .open
            .lock()
            .unwrap()
            .drain()
            .map(|(_, meet)| meet)
            .collect();
        for Meet { stop, task, .. } in meets {
            drop(stop);
            let _ = task.await;
        }
        let closing: Vec<JoinHandle<()>> = self
            .closing
            .lock()
            .unwrap()
            .drain()
            .map(|(_, task)| task)
            .collect();
        for task in closing {
            let _ = task.await;
        }
    }
}

/// One meeting endpoint, from stretching the code to closing.
struct Meeting {
    transport: Arc<Transport>,
    code: ShortCode,
    invite: Invite,
    shared: Arc<Shared>,
}

impl Meeting {
    async fn run(self, expires_at: Option<DateTime<Utc>>, stopped: oneshot::Receiver<()>) {
        let expired = async {
            match expires_at {
                Some(at) => {
                    tokio::time::sleep((at - Utc::now()).to_std().unwrap_or_default()).await
                }
                None => std::future::pending().await,
            }
        };
        let ended = tokio::select! {
            ended = self.meet() => Some(ended),
            () = expired => Some(ShortCodeStatus::Expired),
            _ = stopped => None,
        };
        if let Some(endpoint) = self.shared.endpoint.get() {
            endpoint.close().await;
        }
        if let Some(status) = ended {
            self.shared.set(status);
        }
    }

    /// Runs the meeting until it ends for good; returns why.
    async fn meet(&self) -> ShortCodeStatus {
        let code = self.code.clone();
        let Ok(keys) = tokio::task::spawn_blocking(move || code.derive()).await else {
            return ShortCodeStatus::Failed;
        };
        let id = keys.secret_key.public();
        let resolver = self
            .transport
            .discovery()
            .then(|| PkarrResolver::n0_dns().build(self.transport.endpoint().tls_config().clone()));
        if let Some(resolver) = &resolver
            && published(resolver, id).await
            && self.served(id).await
        {
            return ShortCodeStatus::Collision;
        }
        let endpoint = match self.transport.bind_beside(keys.secret_key, MEET_ALPN).await {
            Ok(endpoint) => self.shared.endpoint.get_or_init(|| endpoint),
            Err(error) => {
                tracing::warn!("starting a short code: {error:#}");
                return ShortCodeStatus::Failed;
            }
        };
        let announce = async {
            match &resolver {
                Some(resolver) => self.announce(resolver, id).await,
                None => self.shared.set(ShortCodeStatus::Ready),
            }
        };
        self.serve(endpoint, &keys.access, announce).await
    }

    /// Whether something answers at `id`: a record of it may be our own from before, which
    /// nothing serves any more.
    async fn served(&self, id: EndpointId) -> bool {
        match timeout(LOOKUP_TIMEOUT, self.transport.dial(id, MEET_ALPN)).await {
            Ok(Ok(conn)) => {
                conn.close(code(close::DONE), b"taken");
                true
            }
            _ => false,
        }
    }

    /// Reports the code ready once its record can be looked up.
    async fn announce(&self, resolver: &PkarrResolver, id: EndpointId) {
        let started = Instant::now();
        while !published(resolver, id).await {
            let patient = started.elapsed() < PUBLISH_PATIENCE;
            if !patient {
                self.shared.update(|status| match status {
                    ShortCodeStatus::Starting => ShortCodeStatus::Unpublished,
                    status => status,
                });
            }
            tokio::time::sleep(if patient {
                PUBLISH_CHECK
            } else {
                PUBLISH_RECHECK
            })
            .await;
        }
        self.shared.set(ShortCodeStatus::Ready);
    }

    /// Answers meeting requests (while `announce` runs) until the endpoint closes.
    async fn serve(
        &self,
        endpoint: &Endpoint,
        access: &Access,
        announce: impl Future<Output = ()>,
    ) -> ShortCodeStatus {
        let mut announce = pin!(announce);
        let mut announced = false;
        let slots = Arc::new(Semaphore::new(MAX_MEETING));
        let mut meetings = JoinSet::new();
        loop {
            tokio::select! {
                () = &mut announce, if !announced => announced = true,
                incoming = endpoint.accept() => {
                    let Some(incoming) = incoming else {
                        return ShortCodeStatus::Failed;
                    };
                    let Ok(slot) = slots.clone().try_acquire_owned() else {
                        incoming.refuse();
                        continue;
                    };
                    let (access, invite) = (access.clone(), self.invite.clone());
                    meetings.spawn(async move {
                        let _slot = slot;
                        receive(incoming, &access, invite).await;
                    });
                }
                Some(_) = meetings.join_next() => {}
            }
        }
    }
}

/// Serves one meeting connection: hands `invite` to whoever brings `access`.
async fn receive(incoming: Incoming, access: &Access, invite: Invite) {
    let Ok(Ok(conn)) = timeout(MEET_TIMEOUT, incoming).await else {
        return;
    };
    let peer = conn.remote_id();
    let answered = timeout(MEET_TIMEOUT, async {
        let (mut send, mut recv) = conn.accept_bi().await?;
        let request: MeetRequest = read_frame(&mut recv).await?;
        let response = if request.access.matches(access) {
            MeetResponse::Invite { invite }
        } else {
            MeetResponse::Refused {
                reason: MeetRefusal::WrongCode,
            }
        };
        write_frame(&mut send, &response).await?;
        send.finish()?;
        anyhow::Ok(())
    })
    .await;
    match answered {
        Ok(Ok(())) => {
            // The invitee closes once it has read the answer.
            let _ = timeout(MEET_TIMEOUT, conn.closed()).await;
        }
        Ok(Err(error)) => tracing::debug!(peer = %peer.fmt_short(), "meeting failed: {error:#}"),
        Err(_) => {}
    }
    conn.close(code(close::DONE), b"done");
}

/// Whether n0's pkarr server has a record for `id`.
async fn published(resolver: &PkarrResolver, id: EndpointId) -> bool {
    let Some(mut found) = resolver.resolve(id) else {
        return false;
    };
    matches!(timeout(LOOKUP_TIMEOUT, found.next()).await, Ok(Some(Ok(_))))
}

/// Invitee side: finds the meeting `code` leads to and returns the invite it hands over, once
/// it is the one the code was made for ([`ShortCode::of`]).
pub(crate) async fn fetch(transport: &Transport, short: &ShortCode) -> anyhow::Result<Invite> {
    let stretch = short.clone();
    let keys = tokio::task::spawn_blocking(move || stretch.derive())
        .await
        .context("stretching the code")?;
    let conn = find(transport, keys.secret_key.public()).await?;
    let response = timeout(MEET_TIMEOUT, request(&conn, keys.access)).await;
    conn.close(code(close::DONE), b"met");
    match response
        .map_err(anyhow::Error::from)
        .and_then(|response| response)
        .map_err(RedeemError::Unreachable)?
    {
        MeetResponse::Invite { invite } => {
            let answered = invite.clone();
            let made_for = tokio::task::spawn_blocking(move || ShortCode::of(&answered))
                .await
                .context("checking the code's answer")?;
            if made_for == *short {
                Ok(invite)
            } else {
                Err(RedeemError::Mismatch.into())
            }
        }
        // Found by the code's key, but not by its access secret: another code's.
        MeetResponse::Refused { .. } => Err(RedeemError::Mismatch.into()),
    }
}

/// Dials the meeting endpoint `id` until it answers or [`LOOKUP_WINDOW`] is over: it may not be
/// published yet.
async fn find(transport: &Transport, id: EndpointId) -> Result<Connection, RedeemError> {
    let deadline = Instant::now() + LOOKUP_WINDOW;
    let mut pause = Duration::from_millis(250);
    loop {
        match tokio::time::timeout_at(deadline, transport.dial(id, MEET_ALPN)).await {
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(error)) => tracing::debug!("looking for a short code: {error:#}"),
            Err(_) => break,
        }
        if Instant::now() + pause >= deadline {
            break;
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_secs(2));
    }
    Err(if transport.offline() {
        RedeemError::Offline
    } else {
        RedeemError::NoSuchCode
    })
}

async fn request(conn: &Connection, access: Access) -> anyhow::Result<MeetResponse> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_frame(&mut send, &MeetRequest { access }).await?;
    send.finish()?;
    Ok(read_frame(&mut recv).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::TransportConfig;
    use crate::wire::pair::{INVITE_VERSION, Nonce};
    use iroh::SecretKey;

    /// A meeting ends at its expiry: status expired, endpoint closed.
    #[tokio::test]
    async fn meeting_expires() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let transport = Transport::bind(
            SecretKey::generate(),
            &TransportConfig::local(),
            store.clone(),
        )
        .await
        .unwrap();
        let (events, mut heard) = broadcast::channel(8);
        let meets = Meets::new(Arc::new(transport), store, events);
        let invite = Invite {
            endpoint_id: SecretKey::generate().public(),
            name: "Pau".into(),
            nonce: Nonce::random(),
            session: String::new(),
            v: INVITE_VERSION,
        };
        let expires_at = Utc::now() + TimeDelta::seconds(2);
        let code = ShortCode::random();
        meets.open_invite("id", invite, code.clone(), expires_at);
        assert!(matches!(meets.own(&code), Some(RedeemError::OwnInvite)));
        let of = MeetFor::Invite("id".into());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while seen.last() != Some(&ShortCodeStatus::Expired) {
            let event = tokio::time::timeout_at(deadline, heard.recv()).await;
            assert_eq!(event.unwrap().unwrap(), NodeEvent::Invites);
            seen.push(meets.status(&of).unwrap());
        }
        // A loaded machine may still be stretching the code when it expires.
        assert!(matches!(
            seen[..],
            [ShortCodeStatus::Ready, ShortCodeStatus::Expired] | [ShortCodeStatus::Expired]
        ));
        let endpoint = meets.open.lock().unwrap()[&of]
            .shared
            .endpoint
            .get()
            .cloned();
        assert!(endpoint.is_none_or(|endpoint| endpoint.is_closed()));
        meets.close().await;
        assert!(meets.status(&of).is_none());
    }
}
