//! The one persisted state file (`state.json` in the data dir): display name, friends with
//! their forever share and guest-side data, sessions, and pending invites.
//!
//! Every struct is `#[serde(default)]` and unknown fields are ignored, so later versions read
//! what earlier ones wrote. The other way round needs [`FORMAT`]. Writes are atomic (a temp file renamed into place) and 0600 on
//! unix. Every change is published on a watch channel,
//! which is how share and session edits apply live. What a peer says of itself, and may change
//! as often as it likes, applies at once but reaches the disk later ([`Store::publish`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use iroh::{EndpointId, RelayUrl};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use crate::wire::meet::ShortCode;
use crate::wire::pair::{Invite, Nonce, SESSION_CODE_VERSION};

/// The per-project settings are the policy engine's own types, so a share needs no mapping to
/// be judged.
pub use coop_policy::{
    ChatScope, GitAccess, OrganizeAccess, Preset, ProjectAccess, TerminalAccess, ThreadId,
};

/// File name of the state inside the data dir.
pub const STATE_FILE: &str = "state.json";

/// The state file's format, stored in it as `format` (missing, so 0, before formats were
/// numbered). An app that meets a newer one refuses to start and leaves the file alone. Raise it
/// with any change an older app must not touch: a new enum value, which it could not read, or a
/// field it must not drop when it saves, above all one that limits access. Every older format
/// stays readable.
const FORMAT: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct State {
    pub display_name: String,
    pub friends: BTreeMap<EndpointId, Friend>,
    pub invites: Vec<PendingInvite>,
    /// A self-hosted relay chosen by the user; it replaces the configured relay from the
    /// next [`crate::Node::start`] on.
    pub relay_url: Option<RelayUrl>,
    /// The user turned off notifications about friends' new dev servers.
    pub mute_dev_server_notifications: bool,
    /// Sessions by id (random), live or ended.
    pub sessions: BTreeMap<String, Session>,
    /// Each friend's part of the names their tunnelled servers answer to here
    /// (`<project>.<label>.localhost`, [`crate::hostname`]): given once, unique, kept when they
    /// rename and after they are removed, so it never passes to anyone else and is theirs again
    /// if they come back.
    pub host_labels: BTreeMap<EndpointId, String>,
    /// What T3 Code may still keep of each friend removed since: their environment's port, theirs
    /// again if they come back (T3 Code takes a saved environment back at its old address only),
    /// and its client tokens, by which it is told there that nothing is left. Nothing else.
    pub removed_guests: BTreeMap<EndpointId, GuestData>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Friend {
    pub name: String,
    pub added_at: DateTime<Utc>,
    /// The forever share: what this node shares with the friend until it is changed (host
    /// side). Sessions they are a member of add to it while live.
    pub share: SharePolicy,
    /// Chats the friend started here, by project id: theirs whichever share let them start
    /// it, and visible to them whenever a share of mine covers that project.
    pub created_threads: BTreeMap<String, BTreeSet<ThreadId>>,
    /// This node's local data about the friend's environment (guest side).
    pub guest: GuestData,
    /// They removed this node ([`State::removed_by`]): their share and session memberships are
    /// dropped, and it stops reaching out to them until they befriend it again.
    pub removed_by_peer: bool,
    /// They turned what this node shares off on their side ([`crate::wire::control::PeerState`]'s
    /// `hidden`, applied as it arrives and kept so it holds from the first moment of a
    /// reconnect): they are served an empty environment, as if paused (host side).
    pub hidden_by_peer: bool,
}

impl Friend {
    pub fn new(name: String, added_at: DateTime<Utc>) -> Self {
        Self {
            name,
            added_at,
            ..Self::default()
        }
    }
}

/// A friend's forever share and the pause that holds off everything they get, sessions too.
/// Stored flat: `paused` beside the share's fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SharePolicy {
    /// Master toggle: while paused nothing is shared with the friend, whatever the forever
    /// share or a live session says.
    pub paused: bool,
    #[serde(flatten)]
    pub share: Share,
}

/// What one share gives: a friend's forever share or a session's.
/// The default shares nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Share {
    /// Shared projects by T3 project id. An entry replaces `all_projects` for its project.
    pub projects: BTreeMap<String, ProjectShare>,
    /// What every project of the host's gets, the ones made later too, unless `projects` lists
    /// it; `None` shares only the listed ones. It covers each project's every chat.
    pub all_projects: Option<ProjectAccess>,
    /// Force agent runs the friend triggers into `approval-required`.
    pub require_approval: bool,
    pub terminal: TerminalAccess,
    /// Tunnel dev servers discovered in shared projects.
    pub share_dev_servers: bool,
    /// Ports shared by hand, regardless of project (e.g. a game server).
    pub extra_ports: BTreeSet<u16>,
    /// Dev-server ports withheld while the others are shared.
    pub excluded_ports: BTreeSet<u16>,
}

/// Stored flat: the access's fields beside `chats`, each defaulting to off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectShare {
    #[serde(flatten)]
    pub access: ProjectAccess,
    pub chats: ChatScope,
}

/// A named share for several friends that the host starts and stops. While live,
/// each member who is a friend and not paused gets it on top of their forever share. Ended, it
/// gives nothing and stays as a template until deleted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Session {
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// Its members; each one is a friend. Membership holds for one run: while it is ended,
    /// those not in `ready` were in the last run and are invited again when it starts.
    pub friends: BTreeSet<EndpointId>,
    /// Members who joined while it was ended: still in when it starts. Empty while live.
    pub ready: BTreeSet<EndpointId>,
    /// Friends I invited who have not joined yet: they get nothing from it until they accept
    /// (then they move to `friends`) and are told of it until then. Never a member too.
    pub invited: BTreeSet<EndpointId>,
    pub share: Share,
    /// Its code's secret: what the code's link carries. Lets whoever holds it ask to
    /// join, nothing more. Kept until the host asks for a new code, so the code survives stops
    /// and restarts.
    pub secret: Nonce,
    /// Its short code, `ShortCode::of` the secret and this node's id: kept because deriving it
    /// is deliberately slow (some 0.2 s and 128 MiB), and the code must show at once.
    pub code: ShortCode,
    /// When it went live; `None` while ended. Never persisted: a session ends when the app
    /// does.
    #[serde(skip)]
    pub live_since: Option<DateTime<Utc>>,
}

impl Share {
    /// Whether it shares any project at all.
    pub fn shares_projects(&self) -> bool {
        self.all_projects.is_some() || !self.projects.is_empty()
    }
}

impl Session {
    pub fn is_live(&self) -> bool {
        self.live_since.is_some()
    }

    /// Makes `friend` a member, invited or not: of this run, or while it is ended, of the next.
    pub fn admit(&mut self, friend: EndpointId) {
        self.invited.remove(&friend);
        self.friends.insert(friend);
        if !self.is_live() {
            self.ready.insert(friend);
        }
    }

    /// Takes `friend` out, a member or invited.
    pub fn remove(&mut self, friend: &EndpointId) {
        self.friends.remove(friend);
        self.ready.remove(friend);
        self.invited.remove(friend);
    }

    /// Makes it live, unless it is. Nobody is in again without saying so: the members of the
    /// last run are invited again; only those who joined since it ended stay.
    pub fn start(&mut self) {
        if self.is_live() {
            return;
        }
        let ready = std::mem::take(&mut self.ready);
        self.invited.extend(self.friends.difference(&ready));
        self.friends = ready;
        self.live_since = Some(Utc::now());
    }

    /// What its code carries (its link, and what its short code leads to), from `host` named
    /// `host_name`.
    pub fn invite(&self, host: EndpointId, host_name: &str) -> Invite {
        Invite {
            endpoint_id: host,
            name: host_name.to_owned(),
            nonce: self.secret.clone(),
            session: self.name.clone(),
            v: SESSION_CODE_VERSION,
        }
    }
}

/// Guest-side data about a friend's environment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GuestData {
    /// Fixed localhost port the friend's environment answers on for T3 Code, also after the
    /// friend is removed and added back ([`State::removed_guests`]).
    pub port: Option<u16>,
    /// Bearer tokens the guest proxy issued to the local T3 Code client.
    pub client_tokens: Vec<ClientToken>,
    /// T3 Code presented a credential here that the proxy does not hold (one from a pairing
    /// since replaced, or from before the friend was removed and added again): it keeps a
    /// connection to the friend that cannot work until it pairs again. Cleared when it does.
    pub dead_credential: bool,
    /// The one pairing code T3 Code may currently redeem for a client token.
    pub pairing: Option<PairingCode>,
    /// The app opened T3 Code's pairing for them once by itself (`Node::offer_pairing`); it never
    /// does again. Adding them by hand stays possible.
    pub pairing_offered: bool,
    /// Tunnel every port the friend shares as soon as they share it, instead of when the user
    /// opens it, so links to `localhost:<port>` just work.
    pub auto_open_ports: bool,
    /// The local T3 Code server's link to the friend's environment, for its agents.
    pub agent_link: AgentLink,
    /// "Show in T3 Code" off. The friend's host is told (`PeerState::hidden`) and is trusted to
    /// hold to it: it serves an empty environment, which T3 Code then shows, no ports (so their
    /// tunnels here close) and no tools (so agents' calls are refused there). Here, only no agent
    /// link is made meanwhile. A host too old to know `hidden` ignores it: until they update,
    /// hiding them has no effect.
    pub hidden: bool,
}

impl GuestData {
    /// Whether T3 Code holds a working connection to the friend, as far as the proxy can tell:
    /// it paired, and has presented no credential since that the proxy does not hold.
    pub fn in_t3_code(&self) -> bool {
        !self.client_tokens.is_empty() && !self.dead_credential
    }
}

/// The link through which the local T3 Code server's agents reach the friend's environment
/// (`t3 environment link`). Its credentials are a kind of their own: the link token opens the
/// proxy's `/mcp` and nothing else, the client token never opens `/mcp`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentLink {
    pub status: AgentLinkStatus,
    /// The link attempt in progress: only its sign-in may issue a token.
    pub attempt: Option<String>,
    /// The one pairing code the attempt's sign-in may redeem now.
    pub pairing: Option<PairingCode>,
    /// The token T3 Code's server holds for the link; it opens `/mcp` while `Linked`.
    pub token: Option<ClientToken>,
    /// T3 Code may hold a link to the friend's environment, under this pair's own id
    /// (`guest::environment_id`), never one the friend names: set before the CLI first links
    /// it, cleared once T3 Code holds none. `t3 environment unlink` is owed when it is set.
    pub held: bool,
}

/// Where linking the friend's environment for agents stands, as the UI shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum AgentLinkStatus {
    /// Not linked yet: waits for T3 Code to be paired with the friend and for them to be online.
    #[default]
    NotLinked,
    Linked,
    /// T3 Code's "Linked environments" (Settings → Labs) is off, so it cannot link.
    NeedsLinkedEnvironments,
    /// The friend's coop is too old for agent calls.
    Unsupported,
    /// The last attempt failed; it is tried again later.
    Failed {
        reason: String,
    },
    /// The user removed the link in T3 Code; it is made again only when they ask.
    RemovedByUser,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PairingCode {
    /// base64url SHA-256 of the code; the code itself is never stored.
    pub code_sha256: String,
    pub expires_at: DateTime<Utc>,
}

/// A token the guest proxy issued: to T3 Code (the app) or to its server (the agent link).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClientToken {
    /// base64url SHA-256 of the token; the token itself is never stored.
    pub token_sha256: String,
    pub issued_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PendingInvite {
    /// base64url SHA-256 of the invite nonce; the nonce itself is never stored.
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Whom I accepted by it: nobody else can ask with it. Kept until it expires, so they can
    /// ask again if our answer was lost.
    pub redeemed_by: Option<EndpointId>,
}

impl PendingInvite {
    /// Not yet redeemed and not expired.
    pub fn is_open(&self, now: DateTime<Utc>) -> bool {
        self.redeemed_by.is_none() && self.expires_at > now
    }
}

impl State {
    /// Friend `id`, unless they removed me: their row stays for display and to befriend them
    /// again, but they reach me and get what I share only as a stranger would.
    pub fn friend(&self, id: &EndpointId) -> Option<&Friend> {
        self.friends
            .get(id)
            .filter(|friend| !friend.removed_by_peer)
    }

    /// Friend `id` removed me: their row stays, but what they had is gone, so befriending them
    /// again gives back nothing of it.
    pub fn removed_by(&mut self, id: &EndpointId) {
        let Some(friend) = self.friends.get_mut(id) else {
            return;
        };
        friend.removed_by_peer = true;
        friend.share = SharePolicy::default();
        for session in self.sessions.values_mut() {
            session.remove(id);
        }
    }

    /// The guest data of `id`: a friend's, else what is kept of a removed one's.
    pub fn guest(&self, id: &EndpointId) -> Option<&GuestData> {
        let friend = self.friends.get(id).map(|friend| &friend.guest);
        friend.or_else(|| self.removed_guests.get(id))
    }

    /// Whether T3 Code gets what `id` shares: a [`Self::friend`] the user does not hide. Anyone
    /// else's environment is empty there.
    pub fn shown_in_t3(&self, id: &EndpointId) -> bool {
        self.friend(id).is_some_and(|friend| !friend.guest.hidden)
    }

    /// Whether `id` is a [`Self::friend`].
    pub fn is_friend(&self, id: &EndpointId) -> bool {
        self.friend(id).is_some()
    }

    /// Whether strangers may reach the pairing protocol: while an invite is open or a session is
    /// live. A friend comes in any time, also to ask me to start an ended session.
    pub fn pairs_with_strangers(&self, now: DateTime<Utc>) -> bool {
        self.invites.iter().any(|invite| invite.is_open(now))
            || self.sessions.values().any(Session::is_live)
    }

    /// The session whose secret is `secret`, compared in constant time against every one.
    pub fn session_with_secret(&self, secret: &Nonce) -> Option<(&String, &Session)> {
        let mut found = None;
        for (id, session) in &self.sessions {
            if session.secret.matches(secret) {
                found = Some((id, session));
            }
        }
        found
    }

    /// The friend invite not expired yet whose secret is `secret`, compared as
    /// [`Self::session_with_secret`] does.
    pub fn invite_with_secret(&self, secret: &Nonce, now: DateTime<Utc>) -> Option<&PendingInvite> {
        let digest = secret.digest();
        let mut found = None;
        for invite in &self.invites {
            if bool::from(invite.id.as_bytes().ct_eq(digest.as_bytes())) {
                found = Some(invite);
            }
        }
        found.filter(|invite| invite.expires_at > now)
    }
}

/// The state file: the state's fields beside its format.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Saved<'a> {
    format: u32,
    #[serde(flatten)]
    state: &'a State,
}

/// What is read of the state file before the rest, which a newer format may not parse as.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedFormat {
    format: u32,
}

/// Shared handle to the persisted state.
#[derive(Debug, Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    state: watch::Sender<State>,
    /// Held by the one update in progress, so changes are persisted and published in order
    /// without readers ever waiting on the disk. Holds whether a change was published but not
    /// written yet ([`Store::publish`]).
    writer: Mutex<bool>,
}

impl Store {
    /// Opens (or starts empty) the state in `dir`, creating `dir` if needed. One in an older
    /// format is copied beside it first; one in a newer format is an error.
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        create_private_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(STATE_FILE);
        let state = match fs::read(&path) {
            Ok(bytes) => read_state(&path, &bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => State::default(),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                state: watch::Sender::new(state),
                writer: Mutex::new(false),
            }),
        })
    }

    pub fn snapshot(&self) -> State {
        self.inner.state.borrow().clone()
    }

    /// Reads the state without cloning it. Don't block inside `f`.
    pub fn read<R>(&self, f: impl FnOnce(&State) -> R) -> R {
        f(&self.inner.state.borrow())
    }

    /// Notified after every persisted change.
    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.inner.state.subscribe()
    }

    /// Applies `f` to a copy of the state and, if anything changed, persists then publishes
    /// it. If persisting fails nothing is published and the error is returned.
    pub fn update<R>(&self, f: impl FnOnce(&mut State) -> R) -> anyhow::Result<R> {
        // The state is only replaced after a successful write, so a panic in `f` leaves
        // nothing half-done behind the poisoned lock.
        let mut unsaved = self.writer();
        let mut state = self.snapshot();
        let result = f(&mut state);
        if self.read(|current| *current != state) {
            persist(&self.inner.path, &state)?;
            self.inner.state.send_replace(state);
            *unsaved = false;
        }
        Ok(result)
    }

    /// Applies `f` like [`Self::update`] and publishes the change at once, but leaves writing
    /// it to the next update or [`Self::flush`]: for what a peer may change at any rate, which
    /// must apply at once without costing a disk write each time. A crash loses it.
    pub(crate) fn publish<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut unsaved = self.writer();
        let mut state = self.snapshot();
        let result = f(&mut state);
        if self.read(|current| *current != state) {
            self.inner.state.send_replace(state);
            *unsaved = true;
        }
        result
    }

    /// Writes what [`Self::publish`] left unwritten, if anything.
    pub(crate) fn flush(&self) -> anyhow::Result<()> {
        let mut unsaved = self.writer();
        if *unsaved {
            persist(&self.inner.path, &self.snapshot())?;
            *unsaved = false;
        }
        Ok(())
    }

    fn writer(&self) -> std::sync::MutexGuard<'_, bool> {
        let writer = self.inner.writer.lock();
        writer.unwrap_or_else(PoisonError::into_inner)
    }
}

fn read_state(path: &Path, bytes: &[u8]) -> anyhow::Result<State> {
    let parsing = || format!("parsing {}", path.display());
    let SavedFormat { format } = serde_json::from_slice(bytes).with_context(parsing)?;
    if format > FORMAT {
        bail!(
            "Your data was saved by a newer version of Co-op for T3 Code. Update the app to use it; nothing was changed."
        );
    }
    let state = serde_json::from_slice(bytes).with_context(parsing)?;
    if format < FORMAT {
        let backup = path.with_file_name(format!("{STATE_FILE}.format-{format}.bak"));
        write_private(&backup, bytes)
            .with_context(|| format!("backing up to {}", backup.display()))?;
    }
    Ok(state)
}

fn persist(path: &Path, state: &State) -> anyhow::Result<()> {
    let saved = Saved {
        format: FORMAT,
        state,
    };
    let json = serde_json::to_vec_pretty(&saved)?;
    write_private(path, &json).with_context(|| format!("writing {}", path.display()))
}

/// Creates `dir` if needed and makes it private to the owner (0700 on unix), also when it
/// already existed with looser permissions.
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    restrict(dir, 0o700)
}

/// Sets `path`'s unix permission bits to `mode`; a no-op elsewhere, where the per-user data
/// dir already restricts access.
pub(crate) fn restrict(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Atomically replaces `path` with `bytes`, readable by the owner only (0600 on unix; on
/// Windows the per-user data dir already restricts access).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other(format!("{} has no parent", path.display())))?;
    create_private_dir(dir)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = dir.join(tmp_name);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    #[cfg(unix)]
    {
        // `mode` only applies when the file is created; a stale temp file keeps its own.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use coop_policy::test_support::preset;
    use iroh::SecretKey;

    fn sample_share() -> Share {
        Share {
            projects: BTreeMap::from([(
                "p1".to_owned(),
                ProjectShare {
                    access: ProjectAccess {
                        organize: OrganizeAccess::Tidy,
                        git: GitAccess::Local,
                        ..preset(Preset::Reply)
                    },
                    chats: ChatScope::Selected(BTreeSet::from([ThreadId::new("t1")])),
                },
            )]),
            all_projects: Some(preset(Preset::ReadOnly)),
            require_approval: true,
            terminal: TerminalAccess::View,
            share_dev_servers: true,
            extra_ports: BTreeSet::from([7777]),
            excluded_ports: BTreeSet::from([5173]),
        }
    }

    fn sample_policy() -> SharePolicy {
        SharePolicy {
            paused: true,
            share: sample_share(),
        }
    }

    #[test]
    fn round_trips_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let id = SecretKey::generate().public();
        let mut changes = store.subscribe();
        store
            .update(|s| {
                s.display_name = "Pau".into();
                let mut friend = Friend::new("Max".into(), Utc::now());
                friend.share = sample_policy();
                friend.created_threads =
                    BTreeMap::from([("p1".to_owned(), BTreeSet::from([ThreadId::new("t2")]))]);
                friend.guest.port = Some(41000);
                s.friends.insert(id, friend);
                s.sessions.insert(
                    "s1".to_owned(),
                    Session {
                        name: "Jam".into(),
                        created_at: Utc::now(),
                        friends: BTreeSet::from([id]),
                        ready: BTreeSet::from([id]),
                        invited: BTreeSet::from([SecretKey::generate().public()]),
                        share: sample_share(),
                        secret: Nonce::random(),
                        code: ShortCode::random(),
                        live_since: None,
                    },
                );
            })
            .unwrap();
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();

        // No-op updates neither write nor notify.
        store.update(|s| s.display_name = "Pau".into()).unwrap();
        assert!(!changes.has_changed().unwrap());

        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.snapshot(), store.snapshot());
        assert_eq!(reopened.snapshot().friends[&id].share, sample_policy());
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(STATE_FILE)).unwrap()).unwrap();
        let share = &written["friends"][id.to_string()]["share"];
        assert_eq!(share["paused"], true, "beside the share's fields");
        assert_eq!(share["terminal"], "view");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(STATE_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn tolerates_unknown_and_missing_fields() {
        let dir = tempfile::tempdir().unwrap();
        let id = SecretKey::generate().public();
        let json = format!(
            r#"{{"displayName":"Pau","future":1,"friends":{{"{id}":{{"name":"Max","share":{{"projects":{{"p":{{"chats":{{"type":"selected","threadIds":["a"]}}}}}}}}}}}}}}"#
        );
        fs::write(dir.path().join(STATE_FILE), json).unwrap();
        let state = Store::open(dir.path()).unwrap().snapshot();
        let share = &state.friends[&id].share.share.projects["p"];
        assert_eq!(share.access, ProjectAccess::default());
        assert_eq!(
            share.chats,
            ChatScope::Selected(BTreeSet::from([ThreadId::new("a")]))
        );
    }

    #[test]
    fn a_newer_format_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        // Nothing but its format is readable here.
        let newer = format!(r#"{{"format":{},"friends":"elsewhere"}}"#, FORMAT + 1);
        fs::write(&path, &newer).unwrap();
        let error = Store::open(dir.path()).unwrap_err();
        assert!(error.to_string().contains("newer version"), "{error:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn an_older_format_is_backed_up_before_it_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let backup = dir.path().join("state.json.format-0.bak");
        let older = r#"{"displayName":"Pau"}"#;
        fs::write(&path, older).unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), older);
        store.update(|s| s.display_name = "Max".into()).unwrap();
        let written: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["format"], FORMAT);
        assert_eq!(written["displayName"], "Max");

        // In the current format nothing is backed up, so the older one's copy stays.
        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.snapshot(), store.snapshot());
        assert_eq!(fs::read_to_string(&backup).unwrap(), older);
    }

    /// Live-ness is memory only: whatever was live when the app stopped is ended when it
    /// starts again, and kept as it was otherwise.
    #[test]
    fn every_session_is_ended_when_the_state_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let session = Session {
            name: "Jam".into(),
            created_at: Utc::now(),
            friends: BTreeSet::from([SecretKey::generate().public()]),
            ready: BTreeSet::new(),
            invited: BTreeSet::new(),
            share: sample_share(),
            secret: Nonce::random(),
            code: ShortCode::random(),
            live_since: Some(Utc::now()),
        };
        store
            .update(|s| s.sessions.insert("s1".into(), session.clone()))
            .unwrap();
        let written = fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();
        assert!(!written.contains("liveSince"));
        let reopened = Store::open(dir.path()).unwrap().snapshot();
        assert_eq!(
            reopened.sessions["s1"],
            Session {
                live_since: None,
                ..session
            }
        );
    }

    #[test]
    fn a_friend_who_removed_me_keeps_their_row_but_loses_what_they_had() {
        let id = SecretKey::generate().public();
        let mut state = State::default();
        let mut friend = Friend::new("Ann".into(), Utc::now());
        friend.share = sample_policy();
        friend.guest.port = Some(41000);
        state.friends.insert(id, friend);
        for (name, live_since) in [("live", Some(Utc::now())), ("ended", None)] {
            let session = Session {
                friends: BTreeSet::from([id]),
                ready: BTreeSet::from([id]),
                invited: BTreeSet::from([id]),
                live_since,
                ..Session::default()
            };
            state.sessions.insert(name.into(), session);
        }

        state.removed_by(&id);

        let friend = &state.friends[&id];
        assert!(friend.removed_by_peer);
        assert_eq!(friend.share, SharePolicy::default());
        assert_eq!(friend.name, "Ann");
        assert_eq!(friend.guest.port, Some(41000));
        for session in state.sessions.values() {
            assert!(!session.friends.contains(&id));
            assert!(!session.ready.contains(&id));
            assert!(!session.invited.contains(&id));
        }
    }

    #[test]
    fn a_session_is_found_by_its_secret_only() {
        let mut state = State::default();
        state.sessions.insert("s1".into(), Session::default());
        state.sessions.insert("s2".into(), Session::default());
        let secret = |id: &str| state.sessions[id].secret.clone();
        assert_ne!(secret("s1"), secret("s2"), "never a shared default");
        let found = |secret: &Nonce| state.session_with_secret(secret).map(|(id, _)| id.clone());
        assert_eq!(found(&secret("s1")).as_deref(), Some("s1"));
        assert_eq!(found(&secret("s2")).as_deref(), Some("s2"));
        assert_eq!(found(&Nonce::random()), None);
    }

    #[test]
    fn a_published_change_applies_at_once_and_is_written_later() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.update(|s| s.display_name = "Pau".into()).unwrap();
        let mut changes = store.subscribe();
        changes.mark_unchanged();
        let on_disk = || Store::open(dir.path()).unwrap().snapshot().display_name;

        store.publish(|s| s.display_name = "Max".into());
        assert!(changes.has_changed().unwrap());
        assert_eq!(store.snapshot().display_name, "Max");
        assert_eq!(on_disk(), "Pau", "not written yet");
        store.flush().unwrap();
        assert_eq!(on_disk(), "Max");

        // An update writes it too, with its own change.
        store.publish(|s| s.display_name = "Ada".into());
        store
            .update(|s| s.mute_dev_server_notifications = true)
            .unwrap();
        assert_eq!(on_disk(), "Ada");
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.update(|s| s.display_name = "Pau".into()).unwrap();
        let mut changes = store.subscribe();
        changes.mark_unchanged();
        // A directory where the file goes: the final rename fails.
        fs::remove_file(dir.path().join(STATE_FILE)).unwrap();
        fs::create_dir(dir.path().join(STATE_FILE)).unwrap();
        assert!(store.update(|s| s.display_name = "Max".into()).is_err());
        assert_eq!(store.snapshot().display_name, "Pau");
        assert!(!changes.has_changed().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn tightens_a_loose_data_dir() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        Store::open(&data).unwrap();
        let mode = fs::metadata(&data).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
