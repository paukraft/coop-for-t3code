//! Effect RPC over `/ws`: the default-deny table, the per-RPC rules and the per-socket session.

mod capped;
mod checks;
mod commands;
mod failure;
mod feed;
mod fields;
mod filter;
mod frame;
mod repository;
mod request;
mod session;
mod table;

pub use feed::{Feed, FeedError, FeedOutput};
pub use frame::{MAX_CLIENT_FRAME_BYTES, OVERSIZED_PREFIX_BYTES};
pub(crate) use request::Guard;
// The rules agents' tool calls are judged by (`crate::mcp`): the same as the app's requests.
pub(crate) use checks::{
    APPROVAL_REQUIRED, attachments, cap_model_options, malformed, new_chats, opt_str_field,
    str_field, workspace_strategy,
};
pub(crate) use commands::{CommandDecision, authorize_command};
pub(crate) use filter::match_visible;
pub(crate) use frame::GENERIC_FAILURE;
pub(crate) use request::{Action, Mine, authorize};
pub use session::{Close, Event, Output, Session, close_code};
pub(crate) use table::Rpc;

#[cfg(test)]
mod tests;
