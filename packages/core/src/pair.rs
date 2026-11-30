//! `coop/pair/1`: asking by a code, to be friends or to join a session. The host decides.
//!
//! A friend invite's secret is 256 random bits with a TTL, stored only as its digest and
//! compared in constant time. It lets its holder ask, and is used up by the one I accept. A
//! session's code carries the session's secret, for as long as the session keeps that code.
//!
//! Whoever presents either is put on the host's list of knocks (`crate::knock`), as the friend
//! their endpoint id makes them or as someone new by the name they give, and waits on the open
//! connection for the host to decide. Someone new is told at once if the session is not running;
//! who has what they ask for already (friends, or a member of the live session) is answered at
//! once. Only an asker with the secret learns the session's name. The asker's side of the wait
//! is `crate::join`.
//!
//! Strangers reach this protocol only while an invite is open or a session is live (a friend
//! any time, also to ask me to start an ended session). Until they prove something they hold
//! one of a few places at the [`Door`], for a few seconds at most; whoever only holds places
//! blocks nobody, as a newcomer takes the oldest's. What anyone who knows my endpoint id learns
//! from the handshake is whether something of mine is open to strangers now.
//!
//! The asker brings either as its full link or as a short code that leads to it
//! (`crate::meet`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, TimeDelta, Utc};
use iroh::EndpointId;
use iroh::endpoint::{Connection, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::time::{Instant, timeout, timeout_at};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::join::{Joining, Joins};
use crate::knock::{Answer, Knocks};
use crate::meet::{self, Meets};
use crate::store::{Friend, PendingInvite, State, Store};
use crate::transport::{Transport, close, code};
use crate::wire::meet::ShortCode;
use crate::wire::pair::{
    INVITE_VERSION, Invite, InviteCode, JoinReveal, Nonce, PairRequest, PairResponse, check_number,
};
use crate::wire::{read_frame, write_frame};

pub(crate) const INVITE_TTL: TimeDelta = TimeDelta::hours(24);
pub(crate) const PAIR_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_NAME_CHARS: usize = 64;
/// Strangers' connections held before they proved anything ([`Door`]).
const MAX_STRANGERS: usize = 8;
/// How long a stranger has, in all, from connecting to proving something: their request held.
const STRANGER_DEADLINE: Duration = Duration::from_secs(5);
/// How long the last frame gets to arrive before the connection is closed.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How much longer than its own wait (`join_timeout`) the host holds a request by code before
/// it lets it go anyway: the asker gives up first.
const JOIN_GRACE: Duration = Duration::from_secs(30);

/// Stores a new invite and returns it with what its link carries and its short code (which
/// takes a moment to derive, so it is open only once it has one).
pub(crate) async fn create(
    store: &Store,
    local_id: EndpointId,
) -> anyhow::Result<(PendingInvite, Invite, ShortCode)> {
    let invite = Invite {
        endpoint_id: local_id,
        name: store.read(|state| state.display_name.clone()),
        nonce: Nonce::random(),
        session: String::new(),
        v: INVITE_VERSION,
    };
    let code = derive_code(invite.clone()).await?;
    let now = Utc::now();
    let pending = PendingInvite {
        id: invite.nonce.digest(),
        created_at: now,
        expires_at: now + INVITE_TTL,
        redeemed_by: None,
    };
    store.update(|state| {
        state.invites.retain(|invite| invite.expires_at > now);
        state.invites.push(pending.clone());
    })?;
    Ok((pending, invite, code))
}

/// [`ShortCode::of`] `invite`, off the async runtime.
pub(crate) async fn derive_code(invite: Invite) -> anyhow::Result<ShortCode> {
    tokio::task::spawn_blocking(move || ShortCode::of(&invite))
        .await
        .context("deriving a short code")
}

pub(crate) fn cancel(store: &Store, id: &str) -> anyhow::Result<bool> {
    store.update(|state| {
        let before = state.invites.len();
        state.invites.retain(|invite| invite.id != id);
        state.invites.len() != before
    })
}

pub(crate) fn befriend(state: &mut State, peer: EndpointId, name: String, now: DateTime<Utc>) {
    state
        .friends
        .entry(peer)
        .and_modify(|friend| {
            friend.name.clone_from(&name);
            friend.removed_by_peer = false;
        })
        .or_insert_with(|| Friend::new(name, now));
}

/// A peer-supplied display name: [`clean_text`], and never empty.
pub(crate) fn clean_name(name: &str) -> String {
    let name = clean_text(name, MAX_NAME_CHARS);
    if name.is_empty() {
        "Friend".to_owned()
    } else {
        name
    }
}

/// Peer-supplied text shown in the UI: without control, format (bidi overrides, zero-width
/// characters and the like, which can make a name display as another or hide what follows it)
/// or line and paragraph separator characters, trimmed and at most `max_chars` long.
pub(crate) fn clean_text(text: &str, max_chars: usize) -> String {
    let text: String = text
        .chars()
        .filter(|&c| {
            !matches!(
                get_general_category(c),
                GeneralCategory::Control
                    | GeneralCategory::Format
                    | GeneralCategory::LineSeparator
                    | GeneralCategory::ParagraphSeparator
            )
        })
        .collect();
    text.trim().chars().take(max_chars).collect()
}

/// Why taking a code failed, beside a malformed code ([`InviteError`]) and local I/O.
#[derive(Debug, thiserror::Error)]
pub enum RedeemError {
    #[error("this is your own invite")]
    OwnInvite,
    #[error("this is your own session's code")]
    OwnSession,
    #[error("could not reach whoever made the code")]
    Unreachable(#[source] anyhow::Error),
    /// Nothing answers to the short code: mistyped, expired, used, or the inviter's app is
    /// closed.
    #[error("no invite answers to this code")]
    NoSuchCode,
    /// A short code was not found, and there is no internet to look it up.
    #[error("no internet connection")]
    Offline,
    /// Its host no longer takes it: an invite used, cancelled or expired, or the session got a
    /// new one or is gone.
    #[error("this code no longer works")]
    CodeGone,
    /// The host takes no more requests to join now: too many wait, or I asked too often.
    #[error("the host takes no more requests right now")]
    Busy,
    /// What a short code led to is not what the code was made for: someone else holding the
    /// code answered, or an app from before codes were bound made it (its link works).
    #[error("the answer to this code does not match it")]
    Mismatch,
}

/// Takes `code_text` (link or short code) by asking its host ([`Joins::ask`]). `meets` are this
/// node's own short codes.
pub(crate) async fn enter(
    transport: &Transport,
    meets: &Meets,
    joins: &Arc<Joins>,
    code_text: &str,
) -> anyhow::Result<Joining> {
    let invite = match InviteCode::parse(code_text)? {
        InviteCode::Link(invite) => invite,
        InviteCode::Short(short) => match meets.own(&short) {
            Some(own) => return Err(own.into()),
            None => meet::fetch(transport, &short).await?,
        },
    };
    if invite.endpoint_id == transport.id() {
        let own = if invite.is_session_code() {
            RedeemError::OwnSession
        } else {
            RedeemError::OwnInvite
        };
        return Err(own.into());
    }
    joins.ask(transport, invite).await
}

/// The host's side of `coop/pair/1`.
#[derive(Debug)]
pub(crate) struct PairHandler {
    local_id: EndpointId,
    store: Store,
    knocks: Arc<Knocks>,
    /// How long the asker waits for an answer to a request by code.
    join_timeout: Duration,
    door: Door,
}

impl PairHandler {
    pub(crate) fn new(
        local_id: EndpointId,
        store: Store,
        knocks: Arc<Knocks>,
        join_timeout: Duration,
    ) -> Self {
        Self {
            local_id,
            store,
            knocks,
            join_timeout,
            door: Door::default(),
        }
    }

    /// Serves one connection: a request by the code whose secret it brings, refused at once, or
    /// held as a knock until it is decided, the asker leaves, or it waited too long. Someone new
    /// first goes through the check number's exchange (`crate::wire::pair`). `entry` holds a
    /// stranger's place at the [`Door`] until their request is held (they are capped per code,
    /// `crate::knock`), all within `deadline`.
    async fn serve(
        &self,
        conn: &Connection,
        entry: Option<Entry<'_>>,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let (mut send, mut recv) = timeout_at(deadline, conn.accept_bi()).await??;
        let request: PairRequest = timeout_at(deadline, read_frame(&mut recv)).await??;
        let peer = conn.remote_id();
        // The session it is for, if any, and whether someone new may ask.
        let (found, friend) = self.store.read(|state| {
            let friend = state.is_friend(&peer);
            let session = state
                .session_with_secret(&request.nonce)
                .map(|(id, session)| (Some(id.clone()), session.is_live()));
            let invite = state
                .invite_with_secret(&request.nonce, Utc::now())
                .filter(|invite| friend || invite.redeemed_by.is_none())
                .map(|_| (None, true));
            (session.or(invite), friend)
        });
        let Some((session, open)) = found else {
            let refused = PairResponse::Rejected {
                reason: "this code is not valid (any more)".into(),
            };
            return finish(send, &refused).await;
        };
        // Named only now: whoever gets here holds the code's secret.
        let names = || {
            self.store.read(|state| {
                let session = session.as_ref().and_then(|id| state.sessions.get(id));
                let session = session.map(|session| session.name.clone());
                (state.display_name.clone(), session.unwrap_or_default())
            })
        };
        if !open && !friend {
            let (name, session) = names();
            return finish(send, &PairResponse::NotRunning { name, session }).await;
        }
        let check = if friend {
            None
        } else {
            // Ours goes out only now that theirs is committed to, theirs comes only after.
            let value = Nonce::random();
            let challenge = PairResponse::Challenge {
                value: value.clone(),
            };
            write_frame(&mut send, &challenge).await?;
            let reveal: JoinReveal = timeout_at(deadline, read_frame(&mut recv)).await??;
            if !request.commit.opens(&reveal.value) {
                let refused = PairResponse::Rejected {
                    reason: "the check did not hold".into(),
                };
                return finish(send, &refused).await;
            }
            Some(check_number(
                &request.nonce,
                &self.local_id,
                &peer,
                &reveal.value,
                &value,
            ))
        };
        let asked = self
            .knocks
            .ask(peer, &request.name, session.clone(), request.nonce, check);
        let mut asked = match asked {
            Ok(asked) => asked,
            Err(busy) => {
                tracing::debug!(peer = %peer.fmt_short(), "request by code refused: {busy}");
                return finish(send, &PairResponse::Busy).await;
            }
        };
        drop(entry);
        // Has it already (friends, or a member of the live session): never listed.
        let answer = match asked.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(_) => {
                let (name, session) = names();
                let waiting = PairResponse::Waiting {
                    name,
                    session,
                    friend,
                };
                write_frame(&mut send, &waiting).await?;
                tokio::select! {
                    // Gone: replaced by a newer request of theirs.
                    answer = &mut asked.answer => answer.ok(),
                    _ = conn.closed() => None,
                    () = tokio::time::sleep(self.join_timeout + JOIN_GRACE) => None,
                }
            }
        };
        // Withdrawn now, whatever the answer: it is no longer on the list.
        drop(asked);
        let (name, session) = names();
        let response = match answer {
            None => return Ok(()),
            Some(Answer::Accepted) => PairResponse::Accepted { name, session },
            Some(Answer::Declined) => PairResponse::Declined,
            Some(Answer::NotRunning) => PairResponse::NotRunning { name, session },
        };
        finish(send, &response).await
    }
}

/// Sends the last frame on `send`.
async fn finish(mut send: SendStream, response: &PairResponse) -> anyhow::Result<()> {
    write_frame(&mut send, response).await?;
    send.finish()?;
    Ok(())
}

impl ProtocolHandler for PairHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let friend = self.store.read(|state| state.is_friend(&conn.remote_id()));
        let entry = (!friend).then(|| self.door.enter(&conn));
        let deadline = Instant::now()
            + if friend {
                PAIR_TIMEOUT
            } else {
                STRANGER_DEADLINE
            };
        if let Err(error) = self.serve(&conn, entry, deadline).await {
            tracing::debug!(peer = %conn.remote_id().fmt_short(), "pairing failed: {error:#}");
        }
        // The asker closes once it has read the answer.
        let _ = timeout(CLOSE_WAIT, conn.closed()).await;
        conn.close(code(close::DONE), b"done");
        Ok(())
    }
}

/// Strangers' connections that have not proved anything yet: their request is not held. At most [`MAX_STRANGERS`] at once, each for at most
/// [`STRANGER_DEADLINE`]; a newcomer turns the oldest away rather than being turned away. So
/// whoever only holds connections open blocks nobody: to keep someone out they must open more
/// than [`MAX_STRANGERS`] fresh connections (each a new QUIC handshake) within that person's
/// own few round trips, and keep doing so. Once held, a request counts against its
/// code's cap instead (`crate::knock`); friends never count.
#[derive(Debug, Default)]
struct Door {
    inside: Mutex<(u64, VecDeque<(u64, Connection)>)>,
}

/// A stranger's place at the [`Door`]; leaving it gives the place up.
struct Entry<'a> {
    door: &'a Door,
    id: u64,
}

impl Door {
    fn enter(&self, conn: &Connection) -> Entry<'_> {
        let mut inside = self.inside.lock().unwrap();
        let (next, queue) = &mut *inside;
        if queue.len() >= MAX_STRANGERS
            && let Some((_, oldest)) = queue.pop_front()
        {
            oldest.close(code(close::DONE), b"busy");
        }
        let id = *next;
        *next += 1;
        queue.push_back((id, conn.clone()));
        Entry { door: self, id }
    }
}

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        let mut inside = self.door.inside.lock().unwrap();
        inside.1.retain(|(id, _)| *id != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Max "), "Max");
        assert_eq!(clean_name(""), "Friend");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), MAX_NAME_CHARS);
        assert_eq!(clean_name("Max\u{202E}gnp.exe\n"), "Maxgnp.exe");
        assert_eq!(clean_name("\u{2066}\u{0007}"), "Friend");
        // Zero-width, line and paragraph separators, a word joiner and a BOM: format and
        // separator characters, which hide or reflow what follows them.
        assert_eq!(
            clean_name("Ro\u{200B}bin\u{2028}\u{2029}\u{2060}\u{FEFF}\u{00AD}"),
            "Robin"
        );
        assert_eq!(clean_name("Zoë 李"), "Zoë 李", "letters of any script stay");
    }
}
