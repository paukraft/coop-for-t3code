//! Core of Co-op for T3 Code: everything below the tray UI.
//!
//! One [`Node`] per user. It holds a permanent iroh key (its identity), the persisted
//! [`store`], one iroh endpoint serving four ALPNs ([`wire`]; short codes of invites and live
//! sessions get their own endpoints), a per-friend connection manager with a long-lived control
//! stream, and dev-server tunnels. The T3 Code policy proxy (`host`)
//! plugs in through the [`seams::Host`] trait and the localhost environment proxy (`guest`)
//! through [`PeerHandle`].

mod control;
mod guest;
mod host;
mod hostname;
mod join;
mod knock;
mod meet;
mod node;
mod node_key;
mod pair;
mod peers;
pub mod seams;
mod secret;
pub mod store;
pub mod t3local;
mod t3stream;
mod task;
pub mod transport;
mod tunnel;
mod update;
pub mod wire;

pub use iroh::endpoint::{RecvStream, SendStream};
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};
pub use join::{JoinStatus, Joining};
pub use knock::Knock;
pub use meet::{ShortCodeStatus, ShortCodeView};
pub use node::{
    CreatedInvite, DevServerSharing, FriendView, HostDevServer, InviteView, Node, NodeConfig,
    NodeEvent, SessionError, SessionView, SharedPortView,
};
pub use pair::RedeemError;
pub use peers::{Alpn, LinkState, OpenError, PeerHandle};
pub use update::Updates;
