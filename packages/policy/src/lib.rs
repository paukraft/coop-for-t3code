//! Host-side policy for Co-op for T3 Code: what a friend's T3 Code may see and do on the
//! host's T3 Code server. Transport-free: the host glue feeds it requests, frames and state, and
//! carries out its decisions.
//!
//! Driving it:
//! - Keep one [`World`] per host, fed by an [`rpc::Feed`]: an owner-level
//!   `orchestration.subscribeShell` stream (no omissions) and `subscribeDiscoveredLocalServers`.
//! - Keep one [`Grant`], one [`Identity`] and one [`MintedUrls`] per friend.
//! - For every HTTP request: [`http::decide`], then [`http::rewrite_response`] when asked. Minted
//!   URLs are re-checked against the current [`Policy`] on every use.
//! - For every `/ws`: a [`Session`], fed each frame in both directions with a fresh [`Policy`].
//!   Apply its [`Event`]s before delivering its client frames. When the grant changes with no
//!   frame in flight, carry out what [`Session::on_grant`] returns the same way; while one is
//!   being delivered, [`Session::closes_for`] says whether the socket must close at once.
//! - For every agent tool call (`POST /mcp`, [`http::HttpDecision::Mcp`]): [`mcp::judge`], then
//!   [`mcp::answer`] on T3's result, both with a fresh [`Policy`]; apply the answer's [`Event`]s
//!   as a [`Session`]'s.
//! - For tunnels: the host's own scan of local listeners, placed by [`attribute`] into
//!   [`World::set_dev_servers`]; [`Policy::tunnel_target`] on connect and
//!   [`Policy::advertised_ports`] for the control stream; [`effective_scopes`] for the friend's
//!   auth state.
//!
//! What this does not do: a friend who may reply instructs the host's agent, which acts with
//! the host's own access. The policy keeps the friend's references within the share, but the
//! agent can be asked in plain words to read or do anything it can; the approval cap
//! ([`ChatAccess::requires_approval`]) is the control for that.

mod config;
mod git;
mod grant;
pub mod http;
mod identity;
mod ids;
pub mod mcp;
mod minted;
mod policy;
pub mod rpc;
mod sandbox;
mod scope;
mod shell;
mod tunnel;
mod world;

#[cfg(test)]
mod fixtures;

#[cfg(any(test, feature = "test-support"))]
pub use grant::test_support;
pub use grant::{
    Cap, ChatAccess, ChatScope, GitAccess, Grant, OrganizeAccess, Preset, ProjectAccess,
    ProjectGrant, TerminalAccess,
};
pub use identity::Identity;
pub use ids::{ProjectId, ThreadId};
pub use minted::{MintedUrl, MintedUrls};
pub use policy::Policy;
pub use rpc::{Close, Event, Output, Session, close_code};
pub use scope::{Scope, effective_scopes};
pub use tunnel::{AdvertisedPort, DevServer, Listener, Probe, Socket, TunnelTarget, attribute};
pub use world::{
    LocalServer, Location, MirrorError, ProjectInfo, ProjectListing, ThreadInfo, ThreadListing,
    World,
};
