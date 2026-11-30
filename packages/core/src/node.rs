//! The [`Node`] facade: the one object the tray app holds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use coop_policy::ProjectId;
use iroh::protocol::Router;
use iroh::{EndpointAddr, EndpointId};
use serde::Serialize;
use tokio::sync::{broadcast, watch};

use crate::control::ControlHandler;
use crate::guest::{self, GuestContext};
use crate::host::{HostProxy, grant};
use crate::hostname;
use crate::join::{JOIN_TIMEOUT, Joining, Joins};
use crate::knock::{Knock, Knocks, MAX_KNOCK_CHARS};
use crate::meet::{MeetFor, Meets, SHORT_CODE_TTL, ShortCodeStatus, ShortCodeView};
use crate::node_key::{self, KEY_FILE};
use crate::pair::{self, PairHandler, clean_text};
use crate::peers::{PeerHandle, Peers};
use crate::seams::{
    Changes, Connection, Grant, Host, HostContext, HostFactory, Offer, ProjectInfo, Refresh,
    T3Connection,
};
use crate::secret;
use crate::store::{
    AgentLinkStatus, Friend, GuestData, PendingInvite, Session, Share, SharePolicy, State, Store,
    ThreadId,
};
use crate::t3local::{T3Local, TOKEN_FILE};
use crate::t3stream::T3Handler;
use crate::task::AbortOnDrop;
use crate::transport::{PathInfo, Relay, Transport, TransportConfig, close};
use crate::tunnel::{self, GuestTunnels, OwnPorts, TunnelHandler};
use crate::wire::control::{ControlMessage, PeerState, SessionInfo, SharedPort};
use crate::wire::meet::ShortCode;
use crate::wire::pair::Nonce;
use crate::wire::{CONTROL_ALPN, PAIR_ALPN, T3_ALPN, TUNNEL_ALPN};

/// What friends say of themselves (their names, whether they hide what I share) is written to
/// disk at most this often, however often they change it.
const PEER_SAVE_INTERVAL: Duration = Duration::from_secs(10);
/// What friends cause here by themselves (what they say of themselves, knocks) wakes everything
/// that follows it at most about this often ([`Pace`]).
const PEER_CHANGE_INTERVAL: Duration = Duration::from_secs(1);
/// A friend's invites raise a notification ([`NodeEvent::Invited`]) at most this often.
const INVITE_NOTIFY_INTERVAL: Duration = Duration::from_secs(2 * 60);
/// Longest session name, in characters.
pub(crate) const MAX_SESSION_NAME_CHARS: usize = 64;

pub struct NodeConfig {
    /// Where the key, state and T3 session token live.
    pub data_dir: PathBuf,
    /// Its relay gives way to the user's [`crate::store::State::relay_url`], when set.
    pub transport: TransportConfig,
    /// T3 Code's data dir (see [`T3Local::default_home`]).
    pub t3_home: PathBuf,
    /// Talk to this T3 Code server instead of the one in its runtime file.
    pub t3_origin: Option<String>,
    /// Builds the host module; [`HostProxy`] by default.
    pub host: HostFactory,
    /// The already open store of `data_dir`, instead of opening it again: successive nodes
    /// sharing one store keep every write, also those still in flight on a node shutting down.
    pub store: Option<Store>,
    /// How long my request to join a session waits for its host (10 minutes); the host holds
    /// one a little longer. Shorter in tests.
    pub join_timeout: Duration,
}

impl NodeConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            transport: TransportConfig::default(),
            t3_home: T3Local::default_home().unwrap_or_else(|| PathBuf::from(".t3")),
            t3_origin: None,
            host: Box::new(|ctx| Arc::new(HostProxy::new(ctx))),
            store: None,
            join_timeout: JOIN_TIMEOUT,
        }
    }

    /// `<OS data dir>/coop-for-t3code`.
    pub fn default_data_dir() -> Option<PathBuf> {
        dirs::data_dir().map(|dir| dir.join("coop-for-t3code"))
    }
}

/// Something the UI should refresh for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeEvent {
    /// Persisted state changed: name, friends, shares, sessions, invites.
    State,
    /// An invite's short code changed status ([`Node::invites`]).
    Invites,
    /// A session's code changed status ([`SessionView::code_status`]).
    Sessions,
    /// My request by someone's code changed ([`Node::joining`]).
    Joining,
    /// A friend's live state changed: online, path, what they share, tunnels.
    Link(EndpointId),
    /// The connection to this machine's T3 Code changed ([`Node::t3_connection`]).
    T3,
    /// This machine's T3 Code changed what friends could be offered, e.g. a dev server started
    /// ([`FriendView::dev_servers`]).
    Host,
    /// `friend` started sharing `port` with this node: once per port, not again when they
    /// reconnect. If their ports open automatically, it is open by now.
    PortShared { friend: EndpointId, port: u16 },
    /// The pending knocks changed ([`Node::knocks`]): one arrived, was replaced or went away.
    /// At most about once a second however often anyone asks ([`PEER_CHANGE_INTERVAL`]).
    Knocks,
    /// Someone asks to join, worth a notification: who (a friend, or someone new by name),
    /// for which session, as [`Node::knocks`] lists it. At most once every few minutes per
    /// friend, and for someone new once every few seconds in all, however often they ask.
    Knocked(Knock),
    /// `friend` invites me to their session `session`, worth a notification: once per invite,
    /// and at most once per [`INVITE_NOTIFY_INTERVAL`] per friend however often they invite.
    Invited {
        friend: EndpointId,
        session: SessionInfo,
    },
}

/// Why the node refused a session, a knock naming one, an answer to a knock or to an invite.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// Empty once trimmed, or longer than 64 characters.
    #[error("a session's name must be 1 to {MAX_SESSION_NAME_CHARS} characters long")]
    BadName,
    #[error("{} is not a friend", .0.fmt_short())]
    NotAFriend(EndpointId),
    /// No such session: mine, or for a knock or an invite, theirs with me in it or invited.
    #[error("no session {0}")]
    Unknown(String),
    /// No such knock: answered, withdrawn or gone with its session or friend meanwhile.
    #[error("that request is gone")]
    NoSuchKnock(String),
    /// Accepting a friend's knock that asks for access in general: there is nothing to let
    /// them into; share with them instead.
    #[error("the request names no session")]
    NoSession,
    /// Accepting someone new into a session that stopped meanwhile.
    #[error("the session is not running")]
    NotRunning,
}

/// A freshly created invite. Its link and short code are shown once; only `id` can be listed
/// later.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedInvite {
    pub id: String,
    /// The full `coop-for-t3code://invite/…` link.
    pub code: String,
    pub expires_at: DateTime<Utc>,
    /// `K7QM-2XPD`: leads to the link while this node runs, until `short_code_expires_at`.
    pub short_code: String,
    pub short_code_expires_at: DateTime<Utc>,
}

/// An invite not expired yet as the UI shows it: open, or used by `invite.redeemed_by`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteView {
    #[serde(flatten)]
    pub invite: PendingInvite,
    /// `None` once this node restarted since: its short code is gone, the link still works.
    pub short_code: Option<ShortCodeView>,
}

/// One of my dev servers in a project a share covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDevServer {
    pub port: SharedPort,
    pub sharing: DevServerSharing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DevServerSharing {
    /// The share offers it.
    Shared,
    /// "Share dev servers" is off in the share.
    Withheld,
    /// I excluded this port in the share ([`Share::excluded_ports`]).
    Excluded,
}

/// A friend as the UI shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendView {
    pub id: EndpointId,
    pub name: String,
    pub added_at: DateTime<Utc>,
    pub online: bool,
    pub path: Option<PathInfo>,
    /// What I share with them for good, and whether that and every session is paused for
    /// them. The sessions they are in are in [`Node::sessions`].
    pub sharing: SharePolicy,
    /// What they last told us about themselves and what they grant us, while online: their
    /// sessions I am a member of ([`PeerState::sessions`]) and invited to
    /// ([`PeerState::invites`]) among it, each by name. While I hide them
    /// ([`Self::hidden`]) they grant nothing but the base scopes.
    pub remote: Option<PeerState>,
    /// Ports they share, and where each is tunnelled here once opened.
    pub shared_ports: Vec<SharedPortView>,
    /// Their ports open as soon as they share them ([`Node::set_auto_open_ports`]).
    pub auto_open_ports: bool,
    /// Dev servers running in projects the forever share covers, and whether it offers each.
    /// Empty while they get nothing shared: paused, or hiding what I share. Ports shared by hand
    /// are not among them.
    pub dev_servers: Vec<HostDevServer>,
    /// Where their T3 environment answers locally.
    pub guest_port: Option<u16>,
    /// They removed this node as a friend; nothing reaches them until they befriend it again.
    pub removed_by_peer: bool,
    /// Whether this machine's T3 Code agents can work in their environment
    /// ([`Node::relink_agents`]).
    pub agent_link: AgentLinkStatus,
    /// I hide what they share: "Show in T3 Code" off ([`Node::set_hidden`],
    /// [`crate::store::GuestData::hidden`]).
    pub hidden: bool,
    /// They hide what I share on their side: nothing reaches them until they show it again.
    pub hidden_by_peer: bool,
}

/// A session as the UI shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// Its members, every one a friend.
    pub friends: BTreeSet<EndpointId>,
    /// Members who joined while it was ended, still in when it starts; the other members, of
    /// its last run, are invited again then. Empty while live.
    pub ready: BTreeSet<EndpointId>,
    /// Friends invited who have not joined yet ([`Node::invite_to_session`]).
    pub invited: BTreeSet<EndpointId>,
    pub share: Share,
    /// When it went live; `None` while ended.
    pub live_since: Option<DateTime<Utc>>,
    /// Dev servers running in projects it covers, and whether it offers each. Empty while it
    /// is ended. Ports shared by hand are not among them.
    pub dev_servers: Vec<HostDevServer>,
    /// Its code, `K7QM-2XPD`: lets whoever has it ask to join while it is live. The same until
    /// [`Node::new_session_code`].
    pub code: String,
    /// Its code as a full link: works where the short code cannot be looked up, and reaches me
    /// while it is ended too (a friend asks me to start it).
    pub link: String,
    /// Where its short code stands; `None` while it is ended, when it is not published.
    pub code_status: Option<ShortCodeStatus>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPortView {
    #[serde(flatten)]
    pub shared: SharedPort,
    /// Where it answers here; `None` until it is opened.
    pub local_port: Option<u16>,
    /// The name it also answers to here, on the same port: `cool-game.benjamin.localhost`.
    /// `None` only until the friend got their label, just after they were added.
    pub named_host: Option<String>,
    /// Why the last connection through it failed (e.g. nothing answers on their side), until
    /// one gets through.
    pub error: Option<String>,
}

impl SharedPortView {
    /// Where it answers here once open, the one to open first: its named URL, which says whose
    /// server it is and keeps it apart from my own localhost apps' cookies; then
    /// `http://localhost:<port>`, which links the friend prints may name.
    pub fn urls(&self) -> Vec<String> {
        let Some(local) = self.local_port else {
            return Vec::new();
        };
        let plain = format!("http://localhost:{local}");
        match &self.named_host {
            Some(host) => vec![format!("http://{host}:{local}"), plain],
            None => vec![plain],
        }
    }
}

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

struct Inner {
    /// Also holds the node's store and T3 Code handle.
    offering: Offering,
    transport: Arc<Transport>,
    peers: Arc<Peers>,
    knocks: Arc<Knocks>,
    meets: Meets,
    joins: Arc<Joins>,
    router: Router,
    events: broadcast::Sender<NodeEvent>,
    /// The empty environments of those who are no friends any more ([`guest::kept`]).
    kept: Mutex<BTreeMap<EndpointId, AbortOnDrop>>,
    reconciler: Mutex<Option<AbortOnDrop>>,
    connection: Connection,
    _reports: [AbortOnDrop; 2],
    _saver: AbortOnDrop,
}

impl Node {
    pub async fn start(config: NodeConfig) -> anyhow::Result<Self> {
        let store = match config.store {
            Some(store) => store,
            None => Store::open(&config.data_dir)?,
        };
        let key = node_key::load_or_create(&config.data_dir.join(KEY_FILE))?;
        let mut t3 = T3Local::new(config.t3_home, config.data_dir.join(TOKEN_FILE));
        if let Some(origin) = config.t3_origin {
            t3 = t3.with_origin(origin);
        }
        let mut transport = config.transport;
        if let Some(url) = store.read(|state| state.relay_url.clone()) {
            transport.relay = Relay::Custom(url);
        }
        let transport = Arc::new(Transport::bind(key, &transport, store.clone()).await?);
        let refresh = Refresh::new();
        let connection = Connection::new();
        let host = (config.host)(HostContext {
            local_id: transport.id(),
            store: store.clone(),
            t3: t3.clone(),
            refresh: refresh.clone(),
            connection: connection.clone(),
        });
        let events = broadcast::channel(64).0;
        let knocks = Arc::new(Knocks::new(store.clone(), events.clone()));
        let peers = Arc::new(Peers::new(transport.clone(), store.clone(), knocks.clone()));
        let meets = Meets::new(transport.clone(), store.clone(), events.clone());
        let joins = Arc::new(Joins::new(
            store.clone(),
            events.clone(),
            config.join_timeout,
        ));
        let own = OwnPorts {
            peers: peers.clone(),
            store: store.clone(),
            t3: t3.clone(),
        };
        let router = Router::builder(transport.endpoint().clone())
            .accept(
                PAIR_ALPN,
                PairHandler::new(
                    transport.id(),
                    store.clone(),
                    knocks.clone(),
                    config.join_timeout,
                ),
            )
            .accept(
                CONTROL_ALPN,
                ControlHandler {
                    transport: transport.clone(),
                    peers: peers.clone(),
                },
            )
            .accept(
                T3_ALPN,
                T3Handler {
                    transport: transport.clone(),
                    host: host.clone(),
                },
            )
            .accept(
                TUNNEL_ALPN,
                TunnelHandler {
                    transport: transport.clone(),
                    gate: Arc::new(tunnel::Gate {
                        host: host.clone(),
                        own: own.clone(),
                    }),
                    changes: Changes::new(&store, &refresh),
                },
            )
            .spawn();
        let reports = AbortOnDrop::spawn(report(
            connection.subscribe(),
            refresh.subscribe(),
            events.clone(),
        ));
        let knocked = AbortOnDrop::spawn(report_knocks(knocks.changes(), events.clone()));
        let inner = Arc::new(Inner {
            offering: Offering {
                store: store.clone(),
                host,
                own,
                t3,
                refresh,
            },
            transport,
            peers,
            knocks,
            meets,
            joins,
            router,
            events,
            kept: Mutex::default(),
            reconciler: Mutex::default(),
            connection,
            _reports: [reports, knocked],
            _saver: AbortOnDrop::spawn(save_peers(store.clone())),
        });
        let reconciler = AbortOnDrop::spawn(reconcile(Arc::downgrade(&inner), store.subscribe()));
        *inner.reconciler.lock().unwrap() = Some(reconciler);
        Ok(Self { inner })
    }

    /// Closes every connection, telling friends this node is shutting down, and stops all
    /// tasks.
    pub async fn shutdown(&self) {
        self.inner.reconciler.lock().unwrap().take();
        self.inner.joins.cancel();
        self.inner.meets.close().await;
        self.inner.peers.clear();
        self.inner.kept.lock().unwrap().clear();
        if let Err(error) = self.inner.router.shutdown().await {
            tracing::warn!("router shutdown: {error}");
        }
        if let Err(error) = self.inner.store().flush() {
            tracing::warn!("saving what friends told: {error:#}");
        }
    }

    pub fn id(&self) -> EndpointId {
        self.inner.transport.id()
    }

    /// Where this node can currently be reached.
    pub fn addr(&self) -> EndpointAddr {
        self.inner.transport.endpoint().addr()
    }

    /// Remembers where a peer can be reached, beside discovery (tests, `TransportConfig::local`).
    pub fn add_addr(&self, addr: EndpointAddr) {
        self.inner.transport.add_addr(addr);
    }

    pub fn set_display_name(&self, name: &str) -> anyhow::Result<()> {
        let name = pair::clean_name(name);
        self.inner.store().update(|state| state.display_name = name)
    }

    /// A friend invite, for one friend: whoever has it can ask ([`Self::knocks`]) until I accept
    /// someone. Its link is valid for 24 h, its short code for an hour while
    /// this node runs. Takes a moment: the short code is slow to derive.
    pub async fn create_invite(&self) -> anyhow::Result<CreatedInvite> {
        let (pending, invite, short_code) = pair::create(self.inner.store(), self.id()).await?;
        let code = invite.to_code();
        let short_code_expires_at = short_code_expiry(&pending);
        self.inner.meets.open_invite(
            &pending.id,
            invite,
            short_code.clone(),
            short_code_expires_at,
        );
        Ok(CreatedInvite {
            id: pending.id,
            code,
            expires_at: pending.expires_at,
            short_code: short_code.to_string(),
            short_code_expires_at,
        })
    }

    /// Invites not cancelled or expired yet: open, or used by whoever redeemed them.
    pub fn invites(&self) -> Vec<InviteView> {
        let now = Utc::now();
        let invites: Vec<PendingInvite> = self.inner.store().read(|state| {
            state
                .invites
                .iter()
                .filter(|invite| invite.expires_at > now)
                .cloned()
                .collect()
        });
        invites
            .into_iter()
            .map(|invite| InviteView {
                short_code: self
                    .inner
                    .meets
                    .status(&MeetFor::Invite(invite.id.clone()))
                    .map(|status| ShortCodeView {
                        status,
                        expires_at: short_code_expiry(&invite),
                    }),
                invite,
            })
            .collect()
    }

    /// Where invite `id`'s short code answers, once it does: for peers that don't find it
    /// through discovery (tests, `TransportConfig::local`), as [`Self::addr`].
    pub fn short_code_addr(&self, id: &str) -> Option<EndpointAddr> {
        self.inner.meets.addr(&MeetFor::Invite(id.to_owned()))
    }

    /// Where session `id`'s short code answers while it is live, as [`Self::short_code_addr`].
    pub fn session_code_addr(&self, id: &str) -> Option<EndpointAddr> {
        self.inner.meets.addr(&MeetFor::Session(id.to_owned()))
    }

    pub fn cancel_invite(&self, id: &str) -> anyhow::Result<bool> {
        pair::cancel(self.inner.store(), id)
    }

    /// Takes a friend invite or a session's code, as link or short code, by asking its host to be
    /// friends or to join. Returns once their app answered (holds my request, has let me in
    /// already, or says the session is not running); [`Self::joining`] then follows it. It
    /// replaces my earlier request. Refusals are [`crate::RedeemError`]s (and
    /// [`crate::wire::pair::InviteError`]s for what is no code).
    pub async fn enter_code(&self, code: &str) -> anyhow::Result<Joining> {
        let inner = &self.inner;
        pair::enter(&inner.transport, &inner.meets, &inner.joins, code).await
    }

    /// My request by someone's code, while it waits and until I dismiss what it ended
    /// as; changes come as [`NodeEvent::Joining`].
    pub fn joining(&self) -> Option<Joining> {
        self.inner.joins.get()
    }

    /// Stops asking (the host's app drops the request), or dismisses how it ended;
    /// `false` if there was nothing.
    pub fn cancel_join(&self) -> bool {
        self.inner.joins.cancel()
    }

    pub fn friends(&self) -> Vec<FriendView> {
        let state = self.inner.store().snapshot();
        state
            .friends
            .keys()
            .filter_map(|id| self.view(&state, id))
            .collect()
    }

    pub fn friend(&self, id: &EndpointId) -> Option<FriendView> {
        self.view(&self.inner.store().snapshot(), id)
    }

    fn view(&self, state: &State, id: &EndpointId) -> Option<FriendView> {
        let friend = state.friends.get(id)?;
        let peer = self.inner.peers.get(id);
        let mut link = peer
            .as_ref()
            .map(|peer| peer.state().borrow().clone())
            .unwrap_or_default();
        if let Some(remote) = &mut link.remote {
            remote.sessions.sort_by(|a, b| by_name(&a.name, &b.name));
            remote.invites.sort_by(|a, b| by_name(&a.name, &b.name));
        }
        let tunnels = self
            .inner
            .peers
            .tunnels(id)
            .map(|tunnels| tunnels.ports().borrow().clone())
            .unwrap_or_default();
        let shared_ports = if friend.guest.hidden {
            Vec::new()
        } else {
            link.remote
                .iter()
                .flat_map(|remote| &remote.ports)
                .map(|shared| {
                    let tunnel = tunnels.get(&shared.port);
                    SharedPortView {
                        local_port: tunnel.map(|tunnel| tunnel.local),
                        named_host: state
                            .host_labels
                            .get(id)
                            .map(|label| hostname::host(label, shared.project_title.as_deref())),
                        error: tunnel.and_then(|tunnel| tunnel.error.clone()),
                        shared: shared.clone(),
                    }
                })
                .collect()
        };
        Some(FriendView {
            id: *id,
            name: friend.name.clone(),
            added_at: friend.added_at,
            online: link.online,
            path: peer.as_ref().and_then(PeerHandle::path),
            sharing: friend.share.clone(),
            remote: link.remote,
            shared_ports,
            auto_open_ports: friend.guest.auto_open_ports,
            dev_servers: if grant::held_off(friend) {
                Vec::new()
            } else {
                self.dev_servers(&friend.share.share, grant::created(friend))
            },
            guest_port: friend.guest.port,
            removed_by_peer: friend.removed_by_peer,
            agent_link: friend.guest.agent_link.status.clone(),
            hidden: friend.guest.hidden,
            hidden_by_peer: friend.hidden_by_peer,
        })
    }

    /// The dev servers `share` could offer (with dev servers shared, none excluded) to whoever
    /// started the chats `created`, minus those shared by hand, each with whether it offers it.
    fn dev_servers(
        &self,
        share: &Share,
        created: BTreeMap<ProjectId, BTreeSet<ThreadId>>,
    ) -> Vec<HostDevServer> {
        let every = Share {
            share_dev_servers: true,
            excluded_ports: Default::default(),
            ..share.clone()
        };
        let grant = Grant {
            created_threads: created,
            ..grant::source(&every)
        };
        let mut ports = self.inner.offering.offer(&grant).ports;
        ports.retain(|port| port.project_id.is_some() && !share.extra_ports.contains(&port.port));
        ports
            .into_iter()
            .map(|port| HostDevServer {
                sharing: if share.excluded_ports.contains(&port.port) {
                    DevServerSharing::Excluded
                } else if share.share_dev_servers {
                    DevServerSharing::Shared
                } else {
                    DevServerSharing::Withheld
                },
                port,
            })
            .collect()
    }

    /// [`Self::dev_servers`] of `share` offered to some member, each having started the chats
    /// of one of `members`; with none, the share's own preview.
    fn members_dev_servers(
        &self,
        share: &Share,
        members: Vec<BTreeMap<ProjectId, BTreeSet<ThreadId>>>,
    ) -> Vec<HostDevServer> {
        if members.is_empty() {
            return self.dev_servers(share, BTreeMap::new());
        }
        let mut servers = BTreeMap::new();
        for created in members {
            for server in self.dev_servers(share, created) {
                servers.entry(server.port.port).or_insert(server);
            }
        }
        servers.into_values().collect()
    }

    pub fn share_policy(&self, id: &EndpointId) -> Option<SharePolicy> {
        self.inner
            .store()
            .read(|state| state.friends.get(id).map(|friend| friend.share.clone()))
    }

    /// Replaces the forever share with `id`, and whether it and every session is paused for
    /// them; applies live. The chats they started stay theirs.
    pub fn set_share_policy(&self, id: &EndpointId, policy: SharePolicy) -> anyhow::Result<()> {
        self.update_friend(id, |friend| friend.share = policy)
    }

    /// Applies `change` to friend `id`; [`SessionError::NotAFriend`] if they are none.
    fn update_friend(
        &self,
        id: &EndpointId,
        change: impl FnOnce(&mut Friend),
    ) -> anyhow::Result<()> {
        self.inner.store().update(|state| {
            state
                .friends
                .get_mut(id)
                .map(change)
                .ok_or(SessionError::NotAFriend(*id))
        })??;
        Ok(())
    }

    /// Forgets `id`, takes them out of every session and invite, drops their knock (a request by code is
    /// declined) and cuts every connection with them at once, telling them they were removed.
    /// The invite they redeemed, if still pending, no longer lets them back in.
    pub fn remove_friend(&self, id: &EndpointId) -> anyhow::Result<bool> {
        let removed = self.inner.store().update(|state| {
            state
                .invites
                .retain(|invite| invite.redeemed_by != Some(*id));
            for session in state.sessions.values_mut() {
                session.remove(id);
            }
            let removed = state.friends.remove(id);
            if let Some(Friend { guest, .. }) = &removed
                && guest.port.is_some()
            {
                let kept = GuestData {
                    port: guest.port,
                    client_tokens: guest.client_tokens.clone(),
                    ..GuestData::default()
                };
                state.removed_guests.insert(*id, kept);
            }
            removed.is_some()
        })?;
        self.inner.peers.remove(id, close::REMOVED);
        Ok(removed)
    }

    /// Every session: the live ones first, the latest started first, then the ended ones by
    /// name.
    pub fn sessions(&self) -> Vec<SessionView> {
        let (sessions, name) = self.inner.store().read(|state| {
            let sessions: Vec<_> = state
                .sessions
                .iter()
                .map(|(id, session)| {
                    let members = grant::members_created(state, session);
                    (id.clone(), session.clone(), members)
                })
                .collect();
            (sessions, state.display_name.clone())
        });
        let mut views: Vec<SessionView> = sessions
            .into_iter()
            .map(|(id, session, members)| {
                let live = session.is_live();
                let link = session.invite(self.id(), &name);
                SessionView {
                    dev_servers: if live {
                        self.members_dev_servers(&session.share, members)
                    } else {
                        Vec::new()
                    },
                    code_status: live
                        .then(|| self.inner.meets.status(&MeetFor::Session(id.clone())))
                        .flatten(),
                    code: session.code.to_string(),
                    link: link.to_code(),
                    id,
                    name: session.name,
                    created_at: session.created_at,
                    friends: session.friends,
                    ready: session.ready,
                    invited: session.invited,
                    share: session.share,
                    live_since: session.live_since,
                }
            })
            .collect();
        views.sort_by(|a, b| match (a.live_since, b.live_since) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => by_name(&a.name, &b.name),
        });
        views
    }

    /// Stores a new session sharing `share`, with a code of its own, live at once if `start`,
    /// and invites `invite` to it ([`Self::invite_to_session`]); returns its id. Its name is
    /// trimmed and 1 to 64 characters long; everyone invited must be a friend. Refusals are
    /// [`SessionError`]s. Takes a moment: its code is slow to derive.
    pub async fn create_session(
        &self,
        name: &str,
        invite: BTreeSet<EndpointId>,
        share: Share,
        start: bool,
    ) -> anyhow::Result<String> {
        let name = session_name(name)?;
        let id = secret::random_token();
        let secret = Nonce::random();
        let code = session_code(self.id(), secret.clone()).await?;
        let now = Utc::now();
        let session = Session {
            name,
            created_at: now,
            friends: BTreeSet::new(),
            ready: BTreeSet::new(),
            invited: invite,
            share,
            secret,
            code,
            live_since: start.then_some(now),
        };
        self.inner.store().update(|state| {
            check_friends(state, &session.invited)?;
            state.sessions.insert(id.clone(), session);
            Ok::<_, SessionError>(())
        })??;
        Ok(id)
    }

    /// Replaces session `id`'s name and share, live or not; applies live. Its name is as for
    /// [`Self::create_session`].
    pub fn update_session(&self, id: &str, name: &str, share: Share) -> anyhow::Result<()> {
        let name = session_name(name)?;
        self.update_session_with(id, |session| {
            session.name = name;
            session.share = share;
        })
    }

    /// Invites friend `friend` to session `id`: they are told, and become a member only once
    /// they accept ([`Self::accept_session_invite`] on their side); until then it gives them
    /// nothing. Nothing changes for a member. Refused for an unknown session or someone who
    /// is not a friend.
    pub fn invite_to_session(&self, id: &str, friend: &EndpointId) -> anyhow::Result<()> {
        self.inner.store().update(|state| {
            if !state.is_friend(friend) {
                return Err(SessionError::NotAFriend(*friend));
            }
            let session = session_mut(state, id)?;
            if !session.friends.contains(friend) {
                session.invited.insert(*friend);
            }
            Ok(())
        })??;
        Ok(())
    }

    /// Takes `friend` out of session `id` at once: a member loses what it gave them, an invite
    /// is withdrawn. Refused for an unknown session only.
    pub fn remove_from_session(&self, id: &str, friend: &EndpointId) -> anyhow::Result<()> {
        self.update_session_with(id, |session| session.remove(friend))
    }

    /// Makes session `id` live, unless it already is; publishes its code. Members of its last
    /// run are invited again ([`crate::store::Session::start`]): only those who joined since it
    /// ended are in. This answers the knocks naming it.
    pub fn start_session(&self, id: &str) -> anyhow::Result<()> {
        self.update_session_with(id, Session::start)
    }

    /// Ends session `id`: from now on it gives nothing, and what its members had open through
    /// it alone is cut; its short code is no longer published, and someone new waiting to join
    /// is told it is not running. It stays to be started again, with the same code.
    pub fn stop_session(&self, id: &str) -> anyhow::Result<()> {
        self.update_session_with(id, |session| session.live_since = None)
    }

    /// Ends and forgets session `id`; requests to join it by code are declined.
    pub fn delete_session(&self, id: &str) -> anyhow::Result<()> {
        self.inner.store().update(|state| {
            state.sessions.remove(id).ok_or_else(|| unknown(id))?;
            Ok::<_, SessionError>(())
        })??;
        Ok(())
    }

    /// Gives session `id` a new code: the old one, short code and link, stops working at once,
    /// and requests to join made with it are declined. Takes a moment, as
    /// [`Self::create_session`].
    pub async fn new_session_code(&self, id: &str) -> anyhow::Result<()> {
        self.inner
            .store()
            .read(|state| state.sessions.contains_key(id).then_some(()))
            .ok_or_else(|| unknown(id))?;
        let secret = Nonce::random();
        let code = session_code(self.id(), secret.clone()).await?;
        self.update_session_with(id, |session| {
            session.secret = secret;
            session.code = code;
        })
    }

    /// Applies `change` to session `id`; [`SessionError::Unknown`] if there is none.
    fn update_session_with(
        &self,
        id: &str,
        change: impl FnOnce(&mut Session),
    ) -> anyhow::Result<()> {
        self.inner
            .store()
            .update(|state| session_mut(state, id).map(change))??;
        Ok(())
    }

    /// Makes `friend`'s shared `port` reachable here and returns the local port it answers
    /// on: the same number when that is unprivileged and free here (on IPv4 and IPv6 loopback
    /// and the wildcard addresses), else a free one. Its name answers there too
    /// ([`SharedPortView::urls`]). Opening
    /// an open port returns it again. It stays open until closed, or until the friend stops
    /// sharing it or goes offline. Must run on the node's runtime, hence `async`.
    pub async fn open_tunnel(&self, friend: &EndpointId, port: u16) -> anyhow::Result<u16> {
        self.tunnels(friend)?.open(port)
    }

    /// Stops listening for `friend`'s `port` here; `false` if it was not open. Opening their
    /// ports automatically leaves it closed until they share it anew.
    pub fn close_tunnel(&self, friend: &EndpointId, port: u16) -> anyhow::Result<bool> {
        Ok(self.tunnels(friend)?.close(port))
    }

    fn tunnels(&self, friend: &EndpointId) -> anyhow::Result<Arc<GuestTunnels>> {
        self.inner
            .peers
            .tunnels(friend)
            .ok_or_else(|| anyhow!("{} is not a friend", friend.fmt_short()))
    }

    /// Whether every port `friend` shares opens here as soon as they share it (as
    /// [`Self::open_tunnel`] would), rather than when asked. Off by default: then nothing
    /// listens here for them until the user opens a port. Turning it off closes the ports it
    /// opened.
    pub fn set_auto_open_ports(&self, friend: &EndpointId, on: bool) -> anyhow::Result<()> {
        self.update_friend(friend, |friend| friend.guest.auto_open_ports = on)
    }

    /// "Show in T3 Code" for `friend`, from my side ([`crate::store::GuestData::hidden`]): their
    /// host is told and serves me an empty environment, as if they had paused, so their projects
    /// and chats leave my T3 Code, their tunnels here close and agents' calls are refused; no
    /// agent link is made meanwhile. Their sessions still show ([`FriendView::remote`]). Shown
    /// again, it all comes back at once. Off by default.
    pub fn set_hidden(&self, friend: &EndpointId, hidden: bool) -> anyhow::Result<()> {
        self.update_friend(friend, |friend| friend.guest.hidden = hidden)
    }

    /// Asks `friend` for access with `text` (cleaned, clamped to 200 characters, may be
    /// empty), optionally naming one of their sessions I am a member of
    /// ([`FriendView::remote`]); it replaces my earlier knock there. Shows them again
    /// ([`Self::set_hidden`]), so what they share then reaches me. Fails unless they are
    /// online, and with [`SessionError::Unknown`] on a session they no longer tell me of.
    pub fn knock(
        &self,
        friend: &EndpointId,
        session: Option<&str>,
        text: &str,
    ) -> anyhow::Result<()> {
        let peer = match session {
            Some(id) => self.told(friend, id, |remote| &remote.sessions)?,
            None => self.peer_of(friend)?,
        };
        peer.send(ControlMessage::Knock {
            session: session.map(str::to_owned),
            text: clean_text(text, MAX_KNOCK_CHARS),
        })?;
        self.set_hidden(friend, false)
    }

    /// Joins `friend`'s session `session` they invite me to ([`FriendView::remote`]): their app
    /// makes me a member, and a live one then shares with me. Shows them again, as
    /// [`Self::knock`]. Fails unless they are online, and with [`SessionError::Unknown`] on an
    /// invite they no longer tell me of.
    pub fn accept_session_invite(&self, friend: &EndpointId, session: &str) -> anyhow::Result<()> {
        self.told(friend, session, |remote| &remote.invites)?
            .send(ControlMessage::Knock {
                session: Some(session.to_owned()),
                text: String::new(),
            })?;
        self.set_hidden(friend, false)
    }

    /// Declines `friend`'s invite to their session `session`; their app drops it. Fails as
    /// [`Self::accept_session_invite`].
    pub fn decline_session_invite(&self, friend: &EndpointId, session: &str) -> anyhow::Result<()> {
        self.told(friend, session, |remote| &remote.invites)?
            .send(ControlMessage::Leave {
                session: session.to_owned(),
            })?;
        Ok(())
    }

    /// Leaves `friend`'s session `session` I am a member of: their app takes me out, and what it
    /// gave me ends at once. Fails unless they are online, and with [`SessionError::Unknown`] on
    /// a session they no longer tell me I am in.
    pub fn leave_session(&self, friend: &EndpointId, session: &str) -> anyhow::Result<()> {
        self.told(friend, session, |remote| &remote.sessions)?
            .send(ControlMessage::Leave {
                session: session.to_owned(),
            })?;
        Ok(())
    }

    fn peer_of(&self, friend: &EndpointId) -> Result<PeerHandle, SessionError> {
        self.inner
            .peers
            .get(friend)
            .ok_or(SessionError::NotAFriend(*friend))
    }

    /// `friend`'s connection, while the list `of` what they tell me has `session`.
    fn told(
        &self,
        friend: &EndpointId,
        session: &str,
        of: fn(&PeerState) -> &Vec<SessionInfo>,
    ) -> anyhow::Result<PeerHandle> {
        let peer = self.peer_of(friend)?;
        let told = peer
            .state()
            .borrow()
            .remote
            .as_ref()
            .is_some_and(|remote| of(remote).iter().any(|theirs| theirs.id == session));
        if !told {
            return Err(unknown(session).into());
        }
        Ok(peer)
    }

    /// Everyone asking me to join, newest first: friends' knocks and requests by code, at most
    /// one per device. Memory only.
    pub fn knocks(&self) -> Vec<Knock> {
        self.inner.knocks.list()
    }

    /// Lets knock `id` in: someone new becomes a friend, and they a member of the session they
    /// ask for, which starts if it is off. Only this, a local action, turns a request into
    /// membership. Refusals are [`SessionError`]s: a friend's knock for access in general
    /// ([`SessionError::NoSession`]: share with them instead), one gone meanwhile, someone new
    /// whose session stopped.
    pub fn accept_knock(&self, id: &str) -> anyhow::Result<()> {
        self.inner.knocks.accept(id)
    }

    /// Declines knock `id`: someone asking by code is told; a friend's knock goes without an
    /// answer, as nothing carries one. `false` if there was none.
    pub fn dismiss_knock(&self, id: &str) -> bool {
        self.inner.knocks.dismiss(id)
    }

    pub fn events(&self) -> broadcast::Receiver<NodeEvent> {
        self.inner.events.subscribe()
    }

    /// This machine's T3 Code projects and threads, for the sharing UI (from the host module).
    pub async fn projects(&self) -> anyhow::Result<Vec<ProjectInfo>> {
        self.inner.offering.host.projects().await
    }

    /// Mints a one-time code (valid 15 min, replacing any earlier one) and returns the
    /// `t3code://pair?…` deep link that pairs `friend`'s environment into the local T3 Code.
    pub fn t3_pair_link(&self, friend: &EndpointId) -> anyhow::Result<String> {
        guest::pair_link(self.inner.store(), friend)
    }

    /// [`Self::t3_pair_link`] for the app to open by itself, so adding `friend` to T3 Code just
    /// works: once ever per friend, when they are online and share something T3 Code shows (a
    /// project, or a live session of theirs I am in), while T3 Code does not have them, I do not
    /// hide them and this machine's T3 Code is connected. `None` otherwise. Remembered as offered
    /// whether or not the user then confirms in T3 Code.
    pub fn offer_pairing(&self, friend: &EndpointId) -> anyhow::Result<Option<String>> {
        let remote = self.inner.peers.get(friend).and_then(|peer| {
            let link = peer.state().borrow().clone();
            link.remote.filter(|_| link.online)
        });
        let t3_connected = matches!(self.t3_connection(), T3Connection::Connected { .. });
        guest::offer_pairing(self.inner.store(), friend, remote.as_ref(), t3_connected)
    }

    /// Links `friend`'s environment into the local T3 Code server for its agents again, as soon
    /// as it can be: also after the user removed the link in T3 Code, which otherwise stays
    /// removed. Replaces a link T3 Code still holds. How it goes shows in
    /// [`FriendView::agent_link`].
    pub fn relink_agents(&self, friend: &EndpointId) -> anyhow::Result<()> {
        self.update_friend(friend, |friend| guest::relink(&mut friend.guest.agent_link))
    }

    /// A friend's connection, for the guest proxy.
    pub fn peer(&self, id: &EndpointId) -> Option<PeerHandle> {
        self.inner.peers.get(id)
    }

    pub fn store(&self) -> &Store {
        self.inner.store()
    }

    /// How the host's own connection to this machine's T3 Code is doing; changes come as
    /// [`NodeEvent::T3`].
    pub fn t3_connection(&self) -> T3Connection {
        self.inner.connection.get()
    }
}

/// A session's short code for `secret`, mine ([`ShortCode::of`] what the code carries; no name
/// is part of it).
async fn session_code(host: EndpointId, secret: Nonce) -> anyhow::Result<ShortCode> {
    let session = Session {
        secret,
        ..Session::default()
    };
    pair::derive_code(session.invite(host, "")).await
}

/// Until when `invite`'s short code works at most: its hour, within the invite's own life.
fn short_code_expiry(invite: &PendingInvite) -> DateTime<Utc> {
    invite.expires_at.min(invite.created_at + SHORT_CODE_TTL)
}

/// A session name as stored: trimmed, 1 to [`MAX_SESSION_NAME_CHARS`] characters.
fn session_name(name: &str) -> Result<String, SessionError> {
    let name = name.trim();
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_SESSION_NAME_CHARS {
        return Err(SessionError::BadName);
    }
    Ok(name.to_owned())
}

/// Names as the UI lists them: case aside, then exactly, so the order is stable.
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// Every one of `ids` is a friend.
fn check_friends(state: &State, ids: &BTreeSet<EndpointId>) -> Result<(), SessionError> {
    match ids.iter().find(|id| !state.is_friend(id)) {
        Some(id) => Err(SessionError::NotAFriend(*id)),
        None => Ok(()),
    }
}

fn session_mut<'a>(state: &'a mut State, id: &str) -> Result<&'a mut Session, SessionError> {
    state.sessions.get_mut(id).ok_or_else(|| unknown(id))
}

fn unknown(id: &str) -> SessionError {
    SessionError::Unknown(id.to_owned())
}

impl Inner {
    fn store(&self) -> &Store {
        &self.offering.store
    }

    /// Runs exactly the friends in the store, except those who removed this node, and the
    /// [`guest::kept`] environments of the others.
    fn sync_friends(&self) {
        let (removed_us, kept): (BTreeMap<EndpointId, bool>, BTreeSet<EndpointId>) =
            self.store().read(|state| {
                let friends = state.friends.iter();
                let removed_us = friends.map(|(id, friend)| (*id, friend.removed_by_peer));
                (removed_us.collect(), guest::kept(state).collect())
            });
        let mut serving = self.kept.lock().unwrap();
        // Stopped first: a friend again listens on the same port.
        serving.retain(|id, _| kept.contains(id));
        for id in self.peers.ids() {
            match removed_us.get(&id) {
                None => self.peers.remove(&id, close::REMOVED),
                Some(true) => self.peers.remove(&id, close::DONE),
                Some(false) => {}
            }
        }
        for (id, removed_us) in removed_us {
            if !removed_us {
                self.start_friend(id);
            }
        }
        for id in kept {
            serving
                .entry(id)
                .or_insert_with(|| AbortOnDrop::spawn(self.serve_guest(self.peers.offline(id))));
        }
    }

    /// `peer`'s environment for T3 Code, until dropped.
    fn serve_guest(&self, peer: PeerHandle) -> impl Future<Output = ()> + Send + use<> {
        let id = peer.id();
        let ctx = GuestContext {
            peer,
            store: self.store().clone(),
            local_id: self.transport.id(),
        };
        async move {
            if let Err(error) = guest::serve(ctx).await {
                tracing::warn!("guest proxy for {} stopped: {error:#}", id.fmt_short());
            }
        }
    }

    /// Unlinks from T3 Code, best effort, the environments of friends removed since `before`
    /// (whose links T3 Code may have held then); returns those it may hold now. Their ids are
    /// this pair's own, never one a friend named.
    fn unlink_removed(&self, before: BTreeSet<EndpointId>) -> BTreeSet<EndpointId> {
        let (now, removed) = self.store().read(|state| {
            let removed: Vec<EndpointId> = before
                .into_iter()
                .filter(|id| !state.friends.contains_key(id))
                .collect();
            (guest::held_links(state).collect(), removed)
        });
        for friend in removed {
            let environment_id = guest::environment_id(&friend, &self.transport.id());
            let t3 = self.offering.t3.clone();
            tokio::spawn(async move {
                if let Err(error) = t3.unlink_environment(&environment_id).await {
                    tracing::warn!("{error:#}");
                }
            });
        }
        now
    }

    fn start_friend(&self, id: EndpointId) {
        if self.peers.get(&id).is_some() {
            return;
        }
        // Subscribed before the first computation, so no change slips between.
        let changes = Changes::new(self.store(), &self.offering.refresh);
        let (local, local_rx) = watch::channel(self.offering.state(id));
        let Some((peer, tunnels)) = self.peers.add(id, local_rx) else {
            return;
        };
        self.peers
            .attach(id, self.offering.clone().publish(id, changes, local));
        let events = self.events.clone();
        self.peers.attach(
            id,
            tunnels.clone().run(move |port| {
                let _ = events.send(NodeEvent::PortShared { friend: id, port });
            }),
        );
        self.peers
            .attach(id, follow(peer.clone(), tunnels, self.events.clone()));
        self.peers
            .attach(id, announce_invites(peer.clone(), self.events.clone()));
        self.peers
            .attach(id, keep_peer(peer.clone(), self.store().clone()));
        self.peers.attach(
            id,
            guest::keep_linked(
                peer.clone(),
                self.store().clone(),
                self.offering.t3.clone(),
                guest::environment_id(&id, &self.transport.id()),
            ),
        );
        self.peers.attach(id, self.serve_guest(peer));
    }
}

async fn reconcile(inner: Weak<Inner>, mut store: watch::Receiver<State>) {
    let mut agent_links = BTreeSet::new();
    loop {
        {
            let Some(inner) = inner.upgrade() else { return };
            if let Err(error) = inner.store().update(hostname::name_friends) {
                tracing::warn!("naming friends' servers: {error:#}");
            }
            // After the removed friends' tasks stopped, a link CLI they ran among them.
            inner.sync_friends();
            // Answers knocks: a member gained a live session, a session stopped or changed code.
            inner.knocks.sync();
            agent_links = inner.unlink_removed(agent_links);
            inner.meets.sync();
            let _ = inner.events.send(NodeEvent::State);
        }
        if store.changed().await.is_err() {
            return;
        }
    }
}

/// Reports changes of the T3 Code connection and of what friends could be offered to the UI.
async fn report(
    mut connection: watch::Receiver<T3Connection>,
    mut refresh: watch::Receiver<u64>,
    events: broadcast::Sender<NodeEvent>,
) {
    loop {
        let event = tokio::select! {
            changed = connection.changed() => changed.map(|()| NodeEvent::T3),
            changed = refresh.changed() => changed.map(|()| NodeEvent::Host),
        };
        let Ok(event) = event else { return };
        let _ = events.send(event);
    }
}

/// Reports changes of the pending knocks to the UI, [`Pace`]d: knocking again and again costs
/// the host no more.
async fn report_knocks(mut changes: watch::Receiver<()>, events: broadcast::Sender<NodeEvent>) {
    let mut pace = Pace::new(PEER_CHANGE_INTERVAL);
    while changes.changed().await.is_ok() {
        pace.ready().await;
        changes.mark_unchanged();
        let _ = events.send(NodeEvent::Knocks);
        pace.applied();
    }
}

/// Reports a friend's link and tunnel changes to the UI.
async fn follow(
    peer: PeerHandle,
    tunnels: Arc<GuestTunnels>,
    events: broadcast::Sender<NodeEvent>,
) {
    let (mut state, mut ports) = (peer.state(), tunnels.ports());
    loop {
        let changed = tokio::select! {
            changed = state.changed() => changed,
            changed = ports.changed() => changed,
        };
        if changed.is_err() {
            return;
        }
        let _ = events.send(NodeEvent::Link(peer.id()));
    }
}

/// Raises [`NodeEvent::Invited`] for each invite a friend sends that was not there when last
/// heard from them (also across reconnects), at most once per [`INVITE_NOTIFY_INTERVAL`].
async fn announce_invites(peer: PeerHandle, events: broadcast::Sender<NodeEvent>) {
    let mut state = peer.state();
    let mut seen = BTreeSet::new();
    let mut notified: Option<tokio::time::Instant> = None;
    loop {
        let invites = state
            .borrow_and_update()
            .remote
            .as_ref()
            .map(|remote| remote.invites.clone());
        if let Some(invites) = invites {
            seen.retain(|id| invites.iter().any(|invite| &invite.id == id));
            for invite in invites {
                if !seen.insert(invite.id.clone()) {
                    continue;
                }
                if notified.is_none_or(|at| at.elapsed() >= INVITE_NOTIFY_INTERVAL) {
                    notified = Some(tokio::time::Instant::now());
                    let _ = events.send(NodeEvent::Invited {
                        friend: peer.id(),
                        session: invite,
                    });
                }
            }
        }
        if state.changed().await.is_err() {
            return;
        }
    }
}

/// Keeps what a friend says of themselves in the store: their name, and whether they hide what
/// I share ([`crate::store::Friend::hidden_by_peer`], kept so it holds from the first moment of
/// a reconnect). Each change wakes everything that follows the store, so it is [`Pace`]d: a
/// friend changing either as often as they like costs the host no more, while hiding and
/// showing again apply at once. Published without a write ([`Store::publish`]), which
/// [`save_peers`] does.
async fn keep_peer(peer: PeerHandle, store: Store) {
    let id = peer.id();
    let mut state = peer.state();
    let mut pace = Pace::new(PEER_CHANGE_INTERVAL);
    loop {
        pace.ready().await;
        let told = state
            .borrow_and_update()
            .remote
            .as_ref()
            .map(|remote| (pair::clean_name(&remote.name), remote.hidden));
        if let Some((name, hidden)) = told {
            let changed = store.publish(|state| {
                let friend = state.friends.get_mut(&id)?;
                let changed = friend.name != name || friend.hidden_by_peer != hidden;
                friend.name = name;
                friend.hidden_by_peer = hidden;
                Some(changed)
            });
            if changed == Some(true) {
                pace.applied();
            }
        }
        if state.changed().await.is_err() {
            return;
        }
    }
}

/// Paces what a friend causes by themselves: two changes in a row apply at once, more at most
/// once per interval on average. Whoever waits for [`Self::ready`] reads the latest change
/// after it, so the ones in between are skipped.
struct Pace {
    interval: Duration,
    /// When the next change would be due if every change came at the interval: one may come
    /// up to an interval ahead of it.
    due: tokio::time::Instant,
}

impl Pace {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            due: tokio::time::Instant::now(),
        }
    }

    /// Once another change may apply.
    async fn ready(&self) {
        if let Some(ahead) = self.due.checked_sub(self.interval) {
            tokio::time::sleep_until(ahead).await;
        }
    }

    /// A change applied now.
    fn applied(&mut self) {
        self.due = self.due.max(tokio::time::Instant::now()) + self.interval;
    }
}

/// Writes what [`keep_peer`] published, at most once per [`PEER_SAVE_INTERVAL`]; the rest goes
/// with shutdown.
async fn save_peers(store: Store) {
    let mut interval = tokio::time::interval(PEER_SAVE_INTERVAL);
    loop {
        interval.tick().await;
        if let Err(error) = store.flush() {
            tracing::warn!("saving what friends told: {error:#}");
        }
    }
}

/// Computes what this node tells each friend over control.
#[derive(Clone)]
struct Offering {
    store: Store,
    host: Arc<dyn Host>,
    own: OwnPorts,
    t3: T3Local,
    refresh: Refresh,
}

impl Offering {
    /// The host's offer, without the ports this node serves itself: it never tunnels to them.
    fn offer(&self, grant: &Grant) -> Offer {
        let mut offer = self.host.offer(grant);
        offer.ports.retain(|port| !self.own.contains(port.port));
        offer
    }

    /// What `id` is told: their grant ([`grant::effective`]) as offered, my sessions they are
    /// a member of and invited to, and whether I hide what they share.
    fn state(&self, id: EndpointId) -> PeerState {
        let (name, grant, sessions, invites, hidden) = self.store.read(|state| {
            let sessions = |of: fn(&Session) -> &BTreeSet<EndpointId>| {
                state
                    .sessions
                    .iter()
                    .filter(|(_, session)| of(session).contains(&id))
                    .map(|(id, session)| SessionInfo {
                        id: id.clone(),
                        name: session.name.clone(),
                        live: session.is_live(),
                        live_since: session.live_since,
                    })
                    .collect()
            };
            (
                state.display_name.clone(),
                grant::effective(state, id),
                sessions(|session| &session.friends),
                sessions(|session| &session.invited),
                state
                    .friends
                    .get(&id)
                    .is_some_and(|friend| friend.guest.hidden),
            )
        });
        let Offer {
            scopes,
            permissions,
            ports,
            projects,
        } = grant.map(|grant| self.offer(&grant)).unwrap_or_default();
        PeerState {
            name,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            t3_version: self.t3.server_version(),
            scopes,
            permissions,
            ports,
            projects,
            sessions,
            invites,
            hidden,
        }
    }

    /// Recomputes `id`'s state on every change; the control session pushes what differs.
    async fn publish(self, id: EndpointId, mut changes: Changes, local: watch::Sender<PeerState>) {
        while changes.next().await {
            let state = self.state(id);
            local.send_if_modified(|current| {
                let changed = *current != state;
                *current = state;
                changed
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_pace_lets_two_changes_through_at_once_then_one_per_interval() {
        let interval = Duration::from_millis(200);
        let mut pace = Pace::new(interval);
        let start = tokio::time::Instant::now();
        for _ in 0..2 {
            pace.ready().await;
            pace.applied();
        }
        assert!(start.elapsed() < interval / 2, "hiding and showing again");
        for _ in 0..3 {
            pace.ready().await;
            pace.applied();
        }
        assert!(start.elapsed() >= interval * 3, "{:?}", start.elapsed());
        // Quiet for long enough, two at once again.
        tokio::time::sleep(interval * 2).await;
        let quiet = tokio::time::Instant::now();
        for _ in 0..2 {
            pace.ready().await;
            pace.applied();
        }
        assert!(quiet.elapsed() < interval / 2);
    }
}
