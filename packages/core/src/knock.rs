//! Knocks: everyone asking the host for something, one list. Host side, memory only, one
//! per asking device: a newer one replaces theirs.
//!
//! Three ways in:
//!
//! - **A friend's knock** over control: a short note, optionally naming one of my
//!   sessions they are a member of ("ask again"). No answer goes back; it goes away when I
//!   dismiss it, once sharing answers it, and when they are no longer a friend this node runs
//!   (removed, or they removed it). Sharing answers it by any path: naming a session, once it
//!   is live with them a member or invited (starting it invites its last run again); naming
//!   none, once they gain any live session (one of theirs starts, or they join one that is
//!   live). A session deleted, or they taken out of it, turns it into a plain ask.
//! - **An invite answered** over control: a friend's knock naming a session I invited them to
//!   makes them a member at once (it is the invite's acceptance, not a request), and
//!   [`Knocks::left`] drops the invite, or their membership. Only my own invite, which they can only take or
//!   leave, lets a friend in without my say there and then.
//! - **A request by code** on `coop/pair/1`: whoever holds a code's secret, a friend
//!   (known by their QUIC-verified endpoint id; the name they type is ignored) or someone new
//!   (known by the name they type, cleaned, beside a check number). It lives exactly as long as
//!   the asker's connection waits ([`Asked`]) and is answered through it, declined when I
//!   dismiss it. By what the code is for:
//!   - *A friend invite:* someone new asks to be friends. Accepted once they are, however that
//!     came about, which uses the invite up; declined when it is used by someone else,
//!     cancelled or expired. Dismissing one leaves the invite to whoever it is for.
//!   - *A session:* accepted once they are a friend and a member of the live session, however
//!     that came about; declined when I replace the session's code, delete the session or
//!     remove the friend; not running when the session stops while someone new waits. A
//!     friend's stays while the session is off: accepting it starts the session.
//!
//! Everything here is a peer's untrusted input and grants nothing: access comes only from the
//! store ([`crate::host::grant`]), which [`Knocks::accept`] changes on the host's own say (an
//! invite taken, only as the host made it). A request names only the session whose secret it
//! holds, a friend's knock only one of mine they are a member of (else none), and no answer
//! tells the asker anything about other sessions.
//! Requests by code are capped per code ([`MAX_CODE_REQUESTS`] waiting), per device
//! ([`MAX_ASKS`] per [`ASK_WINDOW`]) and, for people new to me, per code ([`MAX_NEW_ASKS`] per
//! [`NEW_ASK_WINDOW`]): new devices cost nothing to make, and each request draws a fresh check
//! number, so this bounds how often someone relaying between an asker and me gets to try for
//! a match (some 20 tries while one asker waits: 1 in 500). A flood of them can use the window
//! up for everyone new with that code; a new code starts afresh. Strangers' connections are
//! capped as well (`pair`). Notifications ([`NodeEvent::Knocked`]) come at most once per
//! [`NOTIFY_INTERVAL`] per device, and for people new to me at most [`MAX_NEW_NOTIFY`] per
//! [`NEW_NOTIFY_WINDOW`] in all, also across dismissals and replacements: asking again and
//! again cannot spam the host (accepting someone starts their device's limits afresh), and one stranger cannot use up what others' requests need. Changes to the list are
//! signalled on [`Knocks::changes`], which the node turns into [`NodeEvent::Knocks`] at a
//! bounded rate.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use iroh::EndpointId;
use serde::Serialize;
use tokio::sync::{broadcast, oneshot, watch};

use crate::node::{NodeEvent, SessionError};
use crate::pair::{clean_name, clean_text};
use crate::secret;
use crate::store::{Friend, Session, State, Store};
use crate::wire::pair::Nonce;

/// Longest knock text kept, in characters.
pub(crate) const MAX_KNOCK_CHARS: usize = 200;
/// A device's knocks raise a notification at most this often.
const NOTIFY_INTERVAL: Duration = Duration::from_secs(2 * 60);
/// Requests from people new to me raise at most this many notifications per
/// [`NEW_NOTIFY_WINDOW`], whoever they are: new devices cost nothing to make.
const MAX_NEW_NOTIFY: usize = 3;
const NEW_NOTIFY_WINDOW: Duration = Duration::from_secs(60);
/// Requests one code holds at once.
const MAX_CODE_REQUESTS: usize = 8;
/// Requests by code one device may make per [`ASK_WINDOW`].
const MAX_ASKS: usize = 3;
const ASK_WINDOW: Duration = Duration::from_secs(60);
/// Requests by people new to me one code takes per [`NEW_ASK_WINDOW`].
const MAX_NEW_ASKS: usize = 20;
const NEW_ASK_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Someone asking for something, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Knock {
    pub id: String,
    /// A friend, known by their endpoint id; `None` for someone new, known only by `name`.
    pub friend: Option<EndpointId>,
    /// A friend's name as I know them; otherwise the name they typed, cleaned.
    pub name: String,
    /// The session they ask for. `None`: someone new asks to be friends; a friend, for access in
    /// general, or naming a session they are not a member of (any more).
    pub session: Option<String>,
    /// A friend's note: cleaned, at most [`MAX_KNOCK_CHARS`] characters, may be empty. Empty
    /// for a request by code.
    pub text: String,
    /// Someone new: the 4 digits they see too ([`crate::wire::pair::check_number`]).
    pub check: Option<String>,
    /// When it arrived.
    pub at: DateTime<Utc>,
}

/// How the host answers a request by code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    /// They are a friend, and a member of the live session they asked for.
    Accepted,
    Declined,
    /// The session stopped while someone new waited.
    NotRunning,
}

/// Why a request by code was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Busy {
    #[error("too many requests with this code; try again later")]
    Waiting,
    #[error("too many requests; try again in a minute")]
    Device,
    #[error("too many new people asked with this code lately; try again later")]
    Code,
}

/// When something happened lately, to let at most so many happen within a span.
#[derive(Debug, Default)]
struct Recent(VecDeque<Instant>);

impl Recent {
    /// Whether `max` happened within `span` before `now`; forgets older ones.
    fn full(&mut self, now: Instant, max: usize, span: Duration) -> bool {
        while self
            .0
            .front()
            .is_some_and(|at| now.duration_since(*at) >= span)
        {
            self.0.pop_front();
        }
        self.0.len() >= max
    }

    /// Whether anything happened within `span` before `now`; forgets older ones.
    fn any(&mut self, now: Instant, span: Duration) -> bool {
        self.full(now, 1, span)
    }

    fn note(&mut self, now: Instant) {
        self.0.push_back(now);
    }
}

/// Every pending knock.
#[derive(Debug)]
pub(crate) struct Knocks {
    store: Store,
    events: broadcast::Sender<NodeEvent>,
    /// Fires on every change of the pending knocks.
    changed: watch::Sender<()>,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    /// By the asking device.
    pending: HashMap<EndpointId, Pending>,
    /// When each device's knock last raised a notification, within [`NOTIFY_INTERVAL`].
    notified: HashMap<EndpointId, Recent>,
    /// When requests from people new to me did, within [`NEW_NOTIFY_WINDOW`].
    notified_new: Recent,
    /// When each device asked by code, within [`ASK_WINDOW`].
    asked: HashMap<EndpointId, Recent>,
    /// When people new to me asked with each code (by its secret's digest), within
    /// [`NEW_ASK_WINDOW`].
    asked_new: HashMap<String, Recent>,
    /// Who was a member of which live session (by id) when last looked: a friend who gains one
    /// since had their knock answered.
    live: BTreeSet<(String, EndpointId)>,
}

#[derive(Debug)]
struct Pending {
    id: String,
    /// They were a friend when they asked: shown as that friend.
    friend: bool,
    /// The name they typed, cleaned; shown for someone new only.
    name: String,
    session: Option<String>,
    text: String,
    check: Option<String>,
    at: DateTime<Utc>,
    /// By code: the secret it came with and where its answer goes. Without a session, a friend
    /// invite's.
    code: Option<ByCode>,
}

#[derive(Debug)]
struct ByCode {
    secret: Nonce,
    answer: oneshot::Sender<Answer>,
}

/// A request by code the host holds: withdrawn when dropped, which the asker's connection
/// ending, or the wait for an answer ending otherwise, does.
pub(crate) struct Asked {
    knocks: Arc<Knocks>,
    device: EndpointId,
    id: String,
    pub(crate) answer: oneshot::Receiver<Answer>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.knocks.withdraw(&self.device, &self.id);
    }
}

impl Knocks {
    pub(crate) fn new(store: Store, events: broadcast::Sender<NodeEvent>) -> Self {
        Self {
            store,
            events,
            changed: watch::Sender::new(()),
            inner: Mutex::default(),
        }
    }

    /// Changes whenever the pending knocks do ([`Self::list`]).
    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Friend `friend` knocked over control: their knock replaces any earlier one of theirs.
    /// One naming a session I invited them to accepts the invite instead: they are a member
    /// at once, and nothing is asked.
    pub(crate) fn arrived(&self, friend: EndpointId, session: Option<String>, text: &str) {
        if let Some(id) = &session
            && self.change_session(friend, id, |session| {
                session.invited.contains(&friend) && {
                    session.admit(friend);
                    true
                }
            })
        {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        // Read under the lock and synced first: a friend removed, or a session gained, before
        // now does not touch the knock that comes after it.
        let knock = self.store.read(|state| {
            inner.sync(state);
            let knock = Pending {
                id: secret::random_token(),
                friend: true,
                name: String::new(),
                session,
                text: clean_text(text, MAX_KNOCK_CHARS),
                check: None,
                at: Utc::now(),
                code: None,
            };
            // In the live session it names already: nothing to ask.
            let asks =
                state.is_friend(&friend) && !shared(state, &friend, &knock, &BTreeSet::new());
            asks.then_some(knock)
        });
        if let Some(knock) = knock {
            self.add(inner, friend, knock);
        }
    }

    /// Friend `friend` left my session `id`, or declined my invite to it: out of it at once.
    pub(crate) fn left(&self, friend: EndpointId, id: &str) {
        self.change_session(friend, id, |session| {
            let was_in = session.friends.contains(&friend) || session.invited.contains(&friend);
            session.remove(&friend);
            was_in
        });
    }

    /// Applies `change` to session `id`, on `friend`'s say; whether it applied. Only a change
    /// writes the store, so saying it again and again costs nothing.
    fn change_session(
        &self,
        friend: EndpointId,
        id: &str,
        change: impl FnOnce(&mut Session) -> bool,
    ) -> bool {
        let changed = self
            .store
            .update(|state| state.sessions.get_mut(id).is_some_and(change));
        changed.unwrap_or_else(|error| {
            tracing::warn!(peer = %friend.fmt_short(), "a friend changing a session: {error:#}");
            false
        })
    }

    /// `device` asks by the code whose secret they hold to join `session`, or with none to be
    /// friends: a friend with `check` `None`, someone new by `name` with their check number.
    /// The request replaces any earlier one of theirs. Refused when the code holds too many
    /// requests or the device asked too often.
    pub(crate) fn ask(
        self: &Arc<Self>,
        device: EndpointId,
        name: &str,
        session: Option<String>,
        secret: Nonce,
        check: Option<String>,
    ) -> Result<Asked, Busy> {
        let mut inner = self.inner.lock().unwrap();
        let Inner {
            pending,
            asked,
            asked_new,
            ..
        } = &mut *inner;
        let held = pending
            .iter()
            .filter(|(by, knock)| {
                let code = knock.code.as_ref();
                **by != device && code.is_some_and(|code| code.secret.matches(&secret))
            })
            .count();
        if held >= MAX_CODE_REQUESTS {
            return Err(Busy::Waiting);
        }
        let now = Instant::now();
        asked.retain(|_, times| times.any(now, ASK_WINDOW));
        asked_new.retain(|_, times| times.any(now, NEW_ASK_WINDOW));
        if asked
            .entry(device)
            .or_default()
            .full(now, MAX_ASKS, ASK_WINDOW)
        {
            return Err(Busy::Device);
        }
        let new = check.is_some();
        let code_asks = asked_new.entry(secret.digest()).or_default();
        if new && code_asks.full(now, MAX_NEW_ASKS, NEW_ASK_WINDOW) {
            return Err(Busy::Code);
        }
        if new {
            code_asks.note(now);
        }
        asked.entry(device).or_default().note(now);
        let (answer, answered) = oneshot::channel();
        let id = secret::random_token();
        let mut knock = Pending {
            id: id.clone(),
            friend: check.is_none(),
            name: clean_name(name),
            session,
            text: String::new(),
            check,
            at: Utc::now(),
            code: None,
        };
        let code = ByCode { secret, answer };
        // Has it already: answered at once, never listed.
        match self
            .store
            .read(|state| settle(state, &device, &knock, &code))
        {
            Some(answer) => {
                let _ = code.answer.send(answer);
            }
            None => {
                knock.code = Some(code);
                self.add(inner, device, knock);
            }
        }
        Ok(Asked {
            knocks: self.clone(),
            device,
            id,
            answer: answered,
        })
    }

    /// Adds `knock`, replacing `device`'s earlier one, and notifies if due.
    fn add(&self, mut inner: std::sync::MutexGuard<'_, Inner>, device: EndpointId, knock: Pending) {
        let now = Instant::now();
        let Inner {
            notified,
            notified_new,
            ..
        } = &mut *inner;
        notified.retain(|_, at| at.any(now, NOTIFY_INTERVAL));
        let theirs = notified.entry(device).or_default();
        let notify = !theirs.any(now, NOTIFY_INTERVAL)
            && (knock.friend || !notified_new.full(now, MAX_NEW_NOTIFY, NEW_NOTIFY_WINDOW));
        if notify {
            theirs.note(now);
            if !knock.friend {
                notified_new.note(now);
            }
        }
        let shown = notify.then(|| self.store.read(|state| view(state, &device, &knock)));
        inner.pending.insert(device, knock);
        drop(inner);
        self.changed.send_replace(());
        if let Some(knock) = shown {
            let _ = self.events.send(NodeEvent::Knocked(knock));
        }
    }

    /// The pending knocks as of the store now ([`Self::sync`]), newest first.
    pub(crate) fn list(&self) -> Vec<Knock> {
        let mut inner = self.inner.lock().unwrap();
        let (dropped, mut knocks) = self.store.read(|state| {
            let dropped = inner.sync(state);
            let knocks: Vec<Knock> = inner
                .pending
                .iter()
                .map(|(device, knock)| view(state, device, knock))
                .collect();
            (dropped, knocks)
        });
        drop(inner);
        if dropped {
            self.changed.send_replace(());
        }
        knocks.sort_by_key(|knock| std::cmp::Reverse(knock.at));
        knocks
    }

    /// Accepts knock `id`: someone new becomes a friend, which uses up a friend invite they ask
    /// by, and they a member of the session they ask for, which starts if it is off. Their
    /// answer follows from the store
    /// ([`Self::sync`]). Refused ([`SessionError`]) for a friend's knock that names no session
    /// of theirs, a knock that is gone or settled meanwhile, and someone new whose session
    /// stopped.
    pub(crate) fn accept(&self, id: &str) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let gone = || SessionError::NoSuchKnock(id.to_owned());
        let (device, knock) = inner
            .pending
            .iter()
            .find(|(_, knock)| knock.id == id)
            .ok_or_else(gone)?;
        // Held across the update: a request withdrawn meanwhile is not accepted after it.
        let accepted = self.store.update(|state| {
            match &knock.code {
                Some(code) => match settle(state, device, knock, code) {
                    None => {}
                    Some(Answer::Accepted) => return Ok(()),
                    Some(Answer::NotRunning) => return Err(SessionError::NotRunning),
                    Some(Answer::Declined) => return Err(gone()),
                },
                None if !state.is_friend(device) => return Err(gone()),
                None => {}
            }
            if let (Some(code), None) = (&knock.code, &knock.session) {
                let id = code.secret.digest();
                let invite = state.invites.iter_mut().find(|invite| invite.id == id);
                invite.ok_or_else(gone)?.redeemed_by = Some(*device);
            } else {
                let session = view(state, device, knock)
                    .session
                    .ok_or(SessionError::NoSession)?;
                let session = state.sessions.get_mut(&session).ok_or_else(gone)?;
                // They asked: in this run, also when it starts now.
                session.admit(*device);
                session.start();
            }
            take_in(state, *device, &knock.name);
            Ok(())
        });
        accepted??;
        // The limits are for who I did not let in.
        let device = *device;
        inner.asked.remove(&device);
        inner.notified.remove(&device);
        drop(inner);
        self.sync();
        Ok(())
    }

    /// Drops knock `id`; a request by code is told it was declined. `false` if there was none.
    pub(crate) fn dismiss(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let device = inner
            .pending
            .iter()
            .find_map(|(device, knock)| (knock.id == id).then_some(*device));
        let dropped = device.and_then(|device| inner.pending.remove(&device));
        drop(inner);
        let Some(knock) = dropped else {
            return false;
        };
        if let Some(code) = knock.code {
            let _ = code.answer.send(Answer::Declined);
        }
        self.changed.send_replace(());
        true
    }

    /// `device`'s request `id` is no longer asked for (they cancelled, went away or timed out).
    fn withdraw(&self, device: &EndpointId, id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let theirs = inner
            .pending
            .get(device)
            .is_some_and(|knock| knock.id == id);
        if theirs {
            inner.pending.remove(device);
            drop(inner);
            self.changed.send_replace(());
        }
    }

    /// Brings the knocks in step with the store: see [`Inner::sync`]. Run after every change,
    /// so that what it drops is told at once; [`Self::list`] is in step either way.
    pub(crate) fn sync(&self) {
        let mut inner = self.inner.lock().unwrap();
        let dropped = self.store.read(|state| inner.sync(state));
        drop(inner);
        if dropped {
            self.changed.send_replace(());
        }
    }
}

impl Inner {
    /// Answers and drops what the store settled (see the module docs) and forgets everyone this
    /// node no longer runs; whether a knock went.
    fn sync(&mut self, state: &State) -> bool {
        let live: BTreeSet<(String, EndpointId)> = state
            .sessions
            .iter()
            .filter(|(_, session)| session.is_live())
            .flat_map(|(id, session)| session.friends.iter().map(|friend| (id.clone(), *friend)))
            .collect();
        let gained: BTreeSet<EndpointId> = live
            .difference(&self.live)
            .map(|(_, friend)| *friend)
            .collect();
        self.live = live;
        let before = self.pending.len();
        let settled: Vec<(EndpointId, Option<Answer>)> = self
            .pending
            .iter()
            .filter_map(|(device, knock)| match &knock.code {
                None => (!state.is_friend(device) || shared(state, device, knock, &gained))
                    .then_some((*device, None)),
                Some(code) => {
                    settle(state, device, knock, code).map(|answer| (*device, Some(answer)))
                }
            })
            .collect();
        for (device, answer) in settled {
            let knock = self.pending.remove(&device).expect("pending");
            if let (Some(code), Some(answer)) = (knock.code, answer) {
                let _ = code.answer.send(answer);
            }
        }
        self.pending.len() != before
    }
}

/// Whether sharing answers friend `device`'s `knock` (see the module docs); `gained`: who gained
/// a live session since last looked.
fn shared(
    state: &State,
    device: &EndpointId,
    knock: &Pending,
    gained: &BTreeSet<EndpointId>,
) -> bool {
    match view(state, device, knock).session {
        Some(id) => state.sessions[&id].is_live(),
        None => gained.contains(device),
    }
}

/// How the store has settled `device`'s request by code, if it has.
fn settle(state: &State, device: &EndpointId, knock: &Pending, code: &ByCode) -> Option<Answer> {
    let friend = state.is_friend(device);
    let Some(id) = &knock.session else {
        let open = state
            .invite_with_secret(&code.secret, Utc::now())
            .is_some_and(|invite| invite.redeemed_by.is_none());
        return match (friend, open) {
            (true, _) => Some(Answer::Accepted),
            (false, true) => None,
            (false, false) => Some(Answer::Declined),
        };
    };
    let session = state.sessions.get(id);
    let Some(session) = session.filter(|session| session.secret.matches(&code.secret)) else {
        // Deleted, or its code replaced.
        return Some(Answer::Declined);
    };
    if friend && session.is_live() && session.friends.contains(device) {
        Some(Answer::Accepted)
    } else if knock.friend && !friend {
        Some(Answer::Declined)
    } else if !friend && !session.is_live() {
        Some(Answer::NotRunning)
    } else {
        None
    }
}

/// `knock` as the UI shows it: a friend by their name, a session only while it is theirs to
/// ask for (one they hold the code of, are a member of or are invited to).
fn view(state: &State, device: &EndpointId, knock: &Pending) -> Knock {
    let friend = state.friends.get(device).filter(|_| knock.friend);
    let session = knock.session.clone().filter(|id| {
        knock.code.is_some()
            || state
                .sessions
                .get(id)
                .is_some_and(|s| s.friends.contains(device) || s.invited.contains(device))
    });
    Knock {
        id: knock.id.clone(),
        friend: friend.map(|_| *device),
        name: friend.map_or_else(|| knock.name.clone(), |friend| friend.name.clone()),
        session,
        text: knock.text.clone(),
        check: knock.check.clone(),
        at: knock.at,
    }
}

/// Whoever I accepted is a friend from now on: someone new by the name they gave; a friend who
/// had removed me, asking by code, wants me back.
fn take_in(state: &mut State, device: EndpointId, name: &str) {
    state
        .friends
        .entry(device)
        .or_insert_with(|| Friend::new(name.to_owned(), Utc::now()))
        .removed_by_peer = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Session;
    use iroh::SecretKey;

    struct Fixture {
        _dir: tempfile::TempDir,
        store: Store,
        knocks: Arc<Knocks>,
        events: broadcast::Receiver<NodeEvent>,
        changes: watch::Receiver<()>,
        max: EndpointId,
    }

    /// Max, a friend in session "jam"; "other" without them. Neither live.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let max = SecretKey::generate().public();
        store
            .update(|state| {
                state
                    .friends
                    .insert(max, Friend::new("Max".into(), Utc::now()));
                let session = |friends: BTreeSet<EndpointId>| Session {
                    name: "Jam".into(),
                    friends,
                    ..Session::default()
                };
                state
                    .sessions
                    .insert("jam".into(), session(BTreeSet::from([max])));
                state
                    .sessions
                    .insert("other".into(), session(BTreeSet::new()));
            })
            .unwrap();
        let (events, receiver) = broadcast::channel(64);
        let knocks = Arc::new(Knocks::new(store.clone(), events));
        Fixture {
            changes: knocks.changes(),
            knocks,
            _dir: dir,
            store,
            events: receiver,
            max,
        }
    }

    impl Fixture {
        fn secret(&self, session: &str) -> Nonce {
            self.store
                .read(|state| state.sessions[session].secret.clone())
        }

        fn live(&self, session: &str, on: bool) {
            self.store
                .update(|state| {
                    state.sessions.get_mut(session).unwrap().live_since = on.then(Utc::now);
                })
                .unwrap();
            self.knocks.sync();
        }

        /// Someone new asks for `session` by code.
        fn stranger_asks(&self, session: &str) -> (EndpointId, Asked) {
            let device = SecretKey::generate().public();
            let asked = self
                .knocks
                .ask(
                    device,
                    " Lisa\u{202E} ",
                    Some(session.into()),
                    self.secret(session),
                    Some("1234".into()),
                )
                .unwrap();
            (device, asked)
        }
    }

    fn drain(events: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    fn answer(asked: &mut Asked) -> Option<Answer> {
        asked.answer.try_recv().ok()
    }

    #[test]
    fn a_knock_is_cleaned_clamped_and_names_only_a_session_of_theirs() {
        let mut f = fixture();
        f.knocks
            .arrived(f.max, Some("jam".into()), "  let me in\u{202E}\n ");
        let knock = f.knocks.list().remove(0);
        assert_eq!(
            (knock.friend, knock.name.as_str(), knock.check.as_deref()),
            (Some(f.max), "Max", None)
        );
        assert_eq!(
            (knock.session.as_deref(), knock.text.as_str()),
            (Some("jam"), "let me in")
        );
        assert_eq!(drain(&mut f.events), [NodeEvent::Knocked(knock)]);
        assert!(f.changes.has_changed().unwrap());

        for unknown in ["other", "nope"] {
            f.knocks.arrived(f.max, Some(unknown.into()), "");
            assert_eq!(f.knocks.list()[0].session, None, "{unknown}");
        }
        f.knocks.arrived(f.max, None, &"é".repeat(300));
        let knocks = f.knocks.list();
        assert_eq!(knocks.len(), 1, "one per friend");
        assert_eq!(knocks[0].text.chars().count(), MAX_KNOCK_CHARS);

        let stranger = SecretKey::generate().public();
        f.knocks.arrived(stranger, None, "hi");
        assert_eq!(f.knocks.list().len(), 1, "friends only");
    }

    #[test]
    fn an_invite_is_taken_by_a_knock_naming_it_or_declined() {
        let f = fixture();
        let invite = |session: &str| {
            f.store
                .update(|state| {
                    state
                        .sessions
                        .get_mut(session)
                        .unwrap()
                        .invited
                        .insert(f.max)
                })
                .unwrap();
        };
        let members = |session: &str| {
            f.store.read(|state| {
                let session = &state.sessions[session];
                (
                    session.friends.contains(&f.max),
                    session.invited.contains(&f.max),
                )
            })
        };

        invite("other");
        f.knocks.arrived(f.max, Some("other".into()), "");
        assert_eq!(
            members("other"),
            (true, false),
            "a member, no longer invited"
        );
        assert!(f.knocks.list().is_empty(), "nothing asked");

        f.store
            .update(|state| state.sessions.get_mut("other").unwrap().friends.clear())
            .unwrap();
        invite("other");
        f.knocks.left(f.max, "other");
        assert_eq!(members("other"), (false, false), "declined");
        f.knocks.arrived(f.max, Some("other".into()), "");
        assert_eq!(members("other"), (false, false), "no invite, no way in");
        assert_eq!(f.knocks.list()[0].session, None, "a plain ask");
    }

    #[test]
    fn a_friend_notifies_at_most_once_per_interval() {
        let mut f = fixture();
        f.knocks.arrived(f.max, None, "one");
        let id = f.knocks.list()[0].id.clone();
        assert!(f.knocks.dismiss(&id));
        assert!(!f.knocks.dismiss(&id), "none left");
        drain(&mut f.events);
        f.changes.mark_unchanged();
        f.knocks.arrived(f.max, None, "two");
        f.knocks.arrived(f.max, None, "three");
        assert_eq!(f.knocks.list()[0].text, "three", "the newer replaces it");
        assert!(f.changes.has_changed().unwrap());
        assert_eq!(
            drain(&mut f.events),
            [],
            "no notification so soon, not even after a dismissal"
        );
    }

    #[test]
    fn knocks_go_with_the_friend_and_once_they_gain_a_live_session() {
        let f = fixture();
        f.knocks.arrived(f.max, Some("jam".into()), "");
        f.live("other", true);
        assert_eq!(f.knocks.list().len(), 1, "not a session of theirs");
        f.live("jam", true);
        assert!(f.knocks.list().is_empty(), "started");

        // Live already, a knock stays until they gain another.
        f.knocks.arrived(f.max, None, "more");
        assert_eq!(f.knocks.list().len(), 1);
        f.store
            .update(|state| {
                let other = state.sessions.get_mut("other").unwrap();
                other.friends.insert(f.max);
            })
            .unwrap();
        assert!(f.knocks.list().is_empty(), "joined a live one");
        f.live("jam", false);
        f.live("other", false);

        f.knocks.arrived(f.max, Some("jam".into()), "");
        f.store
            .update(|state| state.sessions.get_mut("jam").unwrap().friends.clear())
            .unwrap();
        assert_eq!(f.knocks.list()[0].session, None, "no longer theirs");

        f.store.update(|state| state.friends.clear()).unwrap();
        assert!(f.knocks.list().is_empty());
    }

    #[test]
    fn a_knock_naming_a_session_is_answered_by_that_one_only() {
        let f = fixture();
        f.store
            .update(|state| {
                let other = state.sessions.get_mut("other").unwrap();
                other.friends.insert(f.max);
            })
            .unwrap();
        f.knocks.arrived(f.max, Some("jam".into()), "");
        f.live("other", true);
        assert_eq!(f.knocks.list().len(), 1, "another session is no answer");
        f.live("jam", true);
        assert!(f.knocks.list().is_empty());
        f.knocks.arrived(f.max, Some("jam".into()), "");
        assert!(f.knocks.list().is_empty(), "in it already: nothing to ask");

        // Deleted: a plain ask, which a live session of theirs answers.
        f.live("jam", false);
        f.live("other", false);
        f.knocks.arrived(f.max, Some("jam".into()), "");
        f.store
            .update(|state| state.sessions.remove("jam"))
            .unwrap();
        assert_eq!(f.knocks.list()[0].session, None);
        f.live("other", true);
        assert!(f.knocks.list().is_empty());
    }

    #[test]
    fn accepting_a_friends_knock_starts_its_session_and_refuses_one_without() {
        let f = fixture();
        f.knocks.arrived(f.max, None, "");
        let id = f.knocks.list()[0].id.clone();
        let refusal = f.knocks.accept(&id).unwrap_err();
        assert_eq!(
            refusal.downcast::<SessionError>().unwrap(),
            SessionError::NoSession
        );
        f.knocks.arrived(f.max, Some("jam".into()), "");
        let id = f.knocks.list()[0].id.clone();
        f.knocks.accept(&id).unwrap();
        assert!(f.store.read(|state| state.sessions["jam"].is_live()));
        assert!(f.knocks.list().is_empty(), "answered by sharing");
        let gone = f.knocks.accept(&id).unwrap_err();
        assert_eq!(
            gone.downcast::<SessionError>().unwrap(),
            SessionError::NoSuchKnock(id)
        );
    }

    #[test]
    fn someone_new_accepted_becomes_a_friend_and_member_and_is_told() {
        let mut f = fixture();
        f.live("other", true);
        drain(&mut f.events);
        let (lisa, mut asked) = f.stranger_asks("other");
        let knock = f.knocks.list().remove(0);
        assert_eq!(
            (
                knock.friend,
                knock.name.as_str(),
                knock.session.as_deref(),
                knock.check.as_deref()
            ),
            (None, "Lisa", Some("other"), Some("1234"))
        );
        assert_eq!(drain(&mut f.events), [NodeEvent::Knocked(knock.clone())]);
        assert_eq!(answer(&mut asked), None, "pending grants nothing");
        assert!(!f.store.read(|state| state.is_friend(&lisa)));

        f.knocks.accept(&knock.id).unwrap();
        assert_eq!(answer(&mut asked), Some(Answer::Accepted));
        f.store.read(|state| {
            assert_eq!(state.friends[&lisa].name, "Lisa");
            assert!(state.sessions["other"].friends.contains(&lisa));
        });
        assert!(f.knocks.list().is_empty());
    }

    #[test]
    fn requests_by_code_settle_with_the_store() {
        let f = fixture();
        f.live("jam", true);
        f.live("other", true);

        // Dismissed: declined.
        let (_, mut asked) = f.stranger_asks("other");
        assert!(f.knocks.dismiss(&f.knocks.list()[0].id));
        assert_eq!(answer(&mut asked), Some(Answer::Declined));

        // Stopped: someone new is told it is not running; a friend stays.
        let (_, mut new) = f.stranger_asks("other");
        let other = f.secret("other");
        let mut max = f
            .knocks
            .ask(f.max, "ignored", Some("other".into()), other, None)
            .unwrap();
        f.live("other", false);
        assert_eq!(answer(&mut new), Some(Answer::NotRunning));
        assert_eq!(answer(&mut max), None);
        let knock = f.knocks.list().remove(0);
        assert_eq!((knock.friend, knock.name.as_str()), (Some(f.max), "Max"));
        // Accepting a friend starts it.
        f.knocks.accept(&knock.id).unwrap();
        assert_eq!(answer(&mut max), Some(Answer::Accepted));
        assert!(f.store.read(|state| state.sessions["other"].is_live()));

        // A new code declines what the old one asked; so does deleting the session.
        let (_, mut old) = f.stranger_asks("other");
        let (_, mut deleted) = f.stranger_asks("jam");
        f.store
            .update(|state| {
                let other = state.sessions.get_mut("other").unwrap();
                other.secret = Nonce::random();
                other.friends.clear();
                state.sessions.remove("jam");
            })
            .unwrap();
        f.knocks.sync();
        assert_eq!(answer(&mut old), Some(Answer::Declined));
        assert_eq!(answer(&mut deleted), Some(Answer::Declined));

        // A friend removed meanwhile is declined, not taken in as someone new.
        let mut max = f
            .knocks
            .ask(f.max, "", Some("other".into()), f.secret("other"), None)
            .unwrap();
        let id = f.knocks.list()[0].id.clone();
        f.store.update(|state| state.friends.clear()).unwrap();
        assert!(f.knocks.accept(&id).is_err());
        assert!(!f.store.read(|state| state.is_friend(&f.max)));
        f.knocks.sync();
        assert_eq!(answer(&mut max), Some(Answer::Declined));
        assert!(f.knocks.list().is_empty());
    }

    #[test]
    fn a_member_of_the_live_session_is_in_at_once() {
        let mut f = fixture();
        f.live("jam", true);
        drain(&mut f.events);
        let mut asked = f
            .knocks
            .ask(f.max, "", Some("jam".into()), f.secret("jam"), None)
            .unwrap();
        assert_eq!(answer(&mut asked), Some(Answer::Accepted));
        assert!(f.knocks.list().is_empty());
        assert_eq!(drain(&mut f.events), [], "nothing to notify");
    }

    /// Each request by someone new draws a fresh check number, so they are capped per code:
    /// trying again and again for a match runs out, while a new code starts afresh.
    #[test]
    fn people_new_to_me_ask_a_code_only_so_often() {
        let f = fixture();
        f.live("other", true);
        for _ in 0..MAX_NEW_ASKS {
            drop(f.stranger_asks("other"));
        }
        let more = f.knocks.ask(
            SecretKey::generate().public(),
            "",
            Some("other".into()),
            f.secret("other"),
            Some("1".into()),
        );
        assert_eq!(more.err(), Some(Busy::Code));
        // A friend is no stranger; another code is another window.
        let max = f
            .knocks
            .ask(f.max, "", Some("other".into()), f.secret("other"), None);
        assert!(max.is_ok());
        f.store
            .update(|state| state.sessions.get_mut("other").unwrap().secret = Nonce::random())
            .unwrap();
        drop(f.stranger_asks("other"));
    }

    /// One stranger asking again and again notifies once, and leaves the budget for people new
    /// to me to others.
    #[test]
    fn one_stranger_cannot_use_up_the_notifications_of_others() {
        let mut f = fixture();
        f.live("other", true);
        drain(&mut f.events);
        let device = SecretKey::generate().public();
        for _ in 0..MAX_ASKS {
            f.knocks
                .ask(
                    device,
                    "",
                    Some("other".into()),
                    f.secret("other"),
                    Some("1".into()),
                )
                .unwrap();
        }
        let (_, _robin) = f.stranger_asks("other");
        let notified = drain(&mut f.events)
            .into_iter()
            .filter(|event| matches!(event, NodeEvent::Knocked(_)))
            .count();
        assert_eq!(
            notified, 2,
            "the stranger once, then the next person new to me"
        );
    }

    #[test]
    fn a_withdrawn_request_goes_and_a_newer_one_replaces_it() {
        let f = fixture();
        f.live("other", true);
        let (_, asked) = f.stranger_asks("other");
        drop(asked);
        assert!(f.knocks.list().is_empty(), "withdrawn");

        let device = SecretKey::generate().public();
        let ask = |name: &str| {
            f.knocks
                .ask(
                    device,
                    name,
                    Some("other".into()),
                    f.secret("other"),
                    Some("1".into()),
                )
                .unwrap()
        };
        let mut first = ask("A");
        let second = ask("B");
        assert_eq!(f.knocks.list().len(), 1, "one per device");
        assert_eq!(f.knocks.list()[0].name, "B");
        assert!(first.answer.try_recv().is_err(), "replaced: no answer");
        // The replaced one leaving does not take the newer with it.
        drop(first);
        assert_eq!(f.knocks.list().len(), 1);
        drop(second);
        assert!(f.knocks.list().is_empty());
    }

    #[test]
    fn requests_are_capped_per_session_and_per_device_and_notify_sparingly() {
        let mut f = fixture();
        f.live("other", true);
        drain(&mut f.events);
        let held: Vec<_> = (0..MAX_CODE_REQUESTS)
            .map(|_| f.stranger_asks("other"))
            .collect();
        assert_eq!(f.knocks.list().len(), MAX_CODE_REQUESTS);
        let notified = drain(&mut f.events)
            .into_iter()
            .filter(|event| matches!(event, NodeEvent::Knocked(_)))
            .count();
        assert_eq!(
            notified, MAX_NEW_NOTIFY,
            "people new to me notify a few times a minute in all"
        );
        let one_more = f.knocks.ask(
            SecretKey::generate().public(),
            "",
            Some("other".into()),
            f.secret("other"),
            Some("1".into()),
        );
        assert_eq!(one_more.err(), Some(Busy::Waiting));
        drop(held);

        let device = SecretKey::generate().public();
        for _ in 0..MAX_ASKS {
            let asked = f.knocks.ask(
                device,
                "",
                Some("other".into()),
                f.secret("other"),
                Some("1".into()),
            );
            assert!(asked.is_ok());
        }
        let again = f.knocks.ask(
            device,
            "",
            Some("other".into()),
            f.secret("other"),
            Some("1".into()),
        );
        assert_eq!(again.err(), Some(Busy::Device), "asked too often");
        assert!(
            f.knocks.list().is_empty(),
            "each one withdrawn as it dropped"
        );
    }
}
