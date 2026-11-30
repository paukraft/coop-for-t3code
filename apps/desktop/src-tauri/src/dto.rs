//! The UI's view of the node: `src/types.ts` in Rust. Every conversion from core types to what
//! the UI sees happens here.

use coop_core::seams::T3Connection;
use coop_core::store::{self, Share, SharePolicy};
use coop_core::transport::PathKind;
use coop_core::wire::control::SessionInfo as CoreSessionInfo;
use coop_core::{
    DevServerSharing, FriendView, HostDevServer, InviteView, JoinStatus, Joining as CoreJoining,
    Knock as CoreKnock, Node, SessionView, SharedPortView, ShortCodeStatus,
};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    id: String,
    display_name: Option<String>,
    t3: LocalT3,
    friends: Vec<Friend>,
    invites: Vec<PendingInvite>,
    sessions: Vec<Session>,
    session_invites: Vec<SessionInvite>,
    knocks: Vec<Knock>,
    joining: Option<Joining>,
    settings: Settings,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum LocalT3 {
    Connecting,
    Connected { version: Option<String> },
    NotRunning,
    NotInstalled,
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Friend {
    id: String,
    name: String,
    link: Link,
    in_t3_code: bool,
    show_in_t3: bool,
    hides_mine: bool,
    /// Core's forever share as it stores it, which is the contract's shape: the capabilities
    /// sit beside each project's `chats`.
    share: SharePolicy,
    shared_projects: Vec<String>,
    shared_ports: Vec<TunnelPort>,
    auto_open_ports: bool,
    dev_servers: Vec<DevServer>,
    /// By name ([`FriendView::remote`]).
    their_sessions: Vec<SessionInfo>,
    agent_link: store::AgentLinkStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum Link {
    Offline,
    Online { path: Option<PathInfo> },
    RemovedYou,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PathInfo {
    kind: PathKind,
    /// Whole milliseconds, so sub-millisecond jitter is no change worth telling the UI.
    rtt_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: String,
    name: String,
    friends: Vec<String>,
    ready: Vec<String>,
    invited: Vec<String>,
    share: Share,
    live_since: Option<i64>,
    dev_servers: Vec<DevServer>,
    code: String,
    link: String,
    code_status: Option<ShortCodeStatus>,
}

/// One of a friend's sessions, as they tell me.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfo {
    id: String,
    name: String,
    live: bool,
    live_since: Option<i64>,
}

/// A friend's invite to one of their sessions, while they are online.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionInvite {
    friend_id: String,
    session_id: String,
    session_name: String,
    live: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Knock {
    id: String,
    friend_id: Option<String>,
    name: String,
    session_id: Option<String>,
    text: String,
    check: Option<String>,
    at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Joining {
    host_name: String,
    friend_id: Option<String>,
    session_name: Option<String>,
    check: Option<String>,
    since: i64,
    status: JoinStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TunnelPort {
    remote_port: u16,
    /// Set once opened.
    local_port: Option<u16>,
    /// Where it answers once opened, the one to open first ([`SharedPortView::urls`]).
    urls: Vec<String>,
    project_title: Option<String>,
    label: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct DevServer {
    port: u16,
    project_title: Option<String>,
    label: Option<String>,
    sharing: DevServerSharing,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingInvite {
    id: String,
    expires_at: i64,
    short_code: Option<ShortCode>,
    redeemed_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShortCode {
    status: ShortCodeStatus,
    expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedInvite {
    id: String,
    code: String,
    expires_at: i64,
    short_code: String,
    short_code_expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// `None` where it isn't offered (an instance on its own data dir).
    pub start_at_login: Option<bool>,
    pub relay_url: Option<String>,
    pub notify_dev_servers: bool,
}

pub fn app_state(node: &Node, start_at_login: Option<bool>) -> AppState {
    let state = node.store().snapshot();
    let views = node.friends();
    let session_invites = views
        .iter()
        .flat_map(|view| {
            let invites = view.remote.iter().flat_map(|remote| &remote.invites);
            invites.map(|invite| SessionInvite {
                friend_id: view.id.to_string(),
                session_id: invite.id.clone(),
                session_name: invite.name.clone(),
                live: invite.live,
            })
        })
        .collect();
    let mut friends: Vec<Friend> = views
        .into_iter()
        .map(|view| {
            let in_t3_code = state
                .friends
                .get(&view.id)
                .is_some_and(|friend| friend.guest.in_t3_code());
            Friend::new(view, in_t3_code)
        })
        .collect();
    friends.sort_by_cached_key(|f| {
        (
            !matches!(f.link, Link::Online { .. }),
            f.name.to_lowercase(),
        )
    });
    AppState {
        id: node.id().to_string(),
        display_name: Some(state.display_name).filter(|name| !name.is_empty()),
        t3: node.t3_connection().into(),
        friends,
        invites: node.invites().into_iter().map(Into::into).collect(),
        sessions: node.sessions().into_iter().map(Into::into).collect(),
        session_invites,
        knocks: node.knocks().into_iter().map(Into::into).collect(),
        joining: node.joining().map(Into::into),
        settings: Settings {
            start_at_login,
            relay_url: state.relay_url.map(|url| url.to_string()),
            notify_dev_servers: !state.mute_dev_server_notifications,
        },
    }
}

impl Friend {
    fn new(view: FriendView, in_t3_code: bool) -> Self {
        let link = if view.removed_by_peer {
            Link::RemovedYou
        } else if view.online {
            Link::Online {
                path: view.path.map(|path| PathInfo {
                    kind: path.kind,
                    rtt_ms: path.rtt_ms.round() as u32,
                }),
            }
        } else {
            Link::Offline
        };
        let remote = view.remote.unwrap_or_default();
        Self {
            id: view.id.to_string(),
            name: view.name,
            link,
            in_t3_code,
            show_in_t3: !view.hidden,
            hides_mine: view.hidden_by_peer,
            share: view.sharing,
            shared_projects: remote.projects,
            shared_ports: view.shared_ports.into_iter().map(Into::into).collect(),
            auto_open_ports: view.auto_open_ports,
            dev_servers: view.dev_servers.into_iter().map(Into::into).collect(),
            their_sessions: remote.sessions.into_iter().map(Into::into).collect(),
            agent_link: view.agent_link,
        }
    }
}

impl From<T3Connection> for LocalT3 {
    fn from(connection: T3Connection) -> Self {
        match connection {
            T3Connection::Connecting => Self::Connecting,
            T3Connection::Connected { version } => Self::Connected { version },
            T3Connection::NotRunning => Self::NotRunning,
            T3Connection::NotInstalled => Self::NotInstalled,
            T3Connection::Failed(reason) => Self::Failed { reason },
        }
    }
}

impl From<SessionView> for Session {
    fn from(view: SessionView) -> Self {
        Self {
            id: view.id,
            name: view.name,
            friends: view.friends.iter().map(ToString::to_string).collect(),
            ready: view.ready.iter().map(ToString::to_string).collect(),
            invited: view.invited.iter().map(ToString::to_string).collect(),
            share: view.share,
            live_since: view.live_since.map(|at| at.timestamp_millis()),
            dev_servers: view.dev_servers.into_iter().map(Into::into).collect(),
            code: view.code,
            link: view.link,
            code_status: view.code_status,
        }
    }
}

impl From<CoreSessionInfo> for SessionInfo {
    fn from(info: CoreSessionInfo) -> Self {
        Self {
            id: info.id,
            name: info.name,
            live: info.live,
            live_since: info.live_since.map(|at| at.timestamp_millis()),
        }
    }
}

impl From<CoreKnock> for Knock {
    fn from(knock: CoreKnock) -> Self {
        Self {
            id: knock.id,
            friend_id: knock.friend.map(|id| id.to_string()),
            name: knock.name,
            session_id: knock.session,
            text: knock.text,
            check: knock.check,
            at: knock.at.timestamp_millis(),
        }
    }
}

impl From<CoreJoining> for Joining {
    fn from(joining: CoreJoining) -> Self {
        Self {
            host_name: joining.host_name,
            friend_id: joining.friend.map(|id| id.to_string()),
            session_name: joining.session_name,
            check: joining.check,
            since: joining.since.timestamp_millis(),
            status: joining.status,
        }
    }
}

impl From<SharedPortView> for TunnelPort {
    fn from(view: SharedPortView) -> Self {
        Self {
            urls: view.urls(),
            remote_port: view.shared.port,
            local_port: view.local_port,
            project_title: view.shared.project_title,
            label: view.shared.label,
            error: view.error,
        }
    }
}

impl From<HostDevServer> for DevServer {
    fn from(server: HostDevServer) -> Self {
        Self {
            port: server.port.port,
            project_title: server.port.project_title,
            label: server.port.label,
            sharing: server.sharing,
        }
    }
}

impl From<InviteView> for PendingInvite {
    fn from(view: InviteView) -> Self {
        Self {
            id: view.invite.id,
            expires_at: view.invite.expires_at.timestamp_millis(),
            short_code: view.short_code.map(|code| ShortCode {
                status: code.status,
                expires_at: code.expires_at.timestamp_millis(),
            }),
            redeemed_by: view.invite.redeemed_by.map(|id| id.to_string()),
        }
    }
}

impl From<coop_core::CreatedInvite> for CreatedInvite {
    fn from(invite: coop_core::CreatedInvite) -> Self {
        Self {
            id: invite.id,
            code: invite.code,
            expires_at: invite.expires_at.timestamp_millis(),
            short_code: invite.short_code,
            short_code_expires_at: invite.short_code_expires_at.timestamp_millis(),
        }
    }
}
