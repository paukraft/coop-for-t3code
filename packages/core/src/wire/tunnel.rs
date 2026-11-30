//! `coop/tunnel/1`: the guest opens one bi-stream per TCP connection and sends a
//! [`TunnelRequest`] frame. The host answers with a [`TunnelResponse`] frame; after `Open` the
//! stream carries raw TCP bytes both ways, each direction ended by stream FIN.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelRequest {
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TunnelResponse {
    Open,
    Denied { reason: String },
}
