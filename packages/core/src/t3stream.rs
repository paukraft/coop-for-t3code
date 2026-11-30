//! Accepts `coop/t3/1` connections from friends and hands each stream to the [`Host`].

use std::fmt;
use std::sync::Arc;

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::task::JoinSet;

use crate::seams::Host;
use crate::transport::Transport;

pub(crate) struct T3Handler {
    pub(crate) transport: Arc<Transport>,
    pub(crate) host: Arc<dyn Host>,
}

impl fmt::Debug for T3Handler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("T3Handler")
    }
}

impl ProtocolHandler for T3Handler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if !self.transport.admit(&conn) {
            return Ok(());
        }
        let friend = conn.remote_id();
        // Dropped with the connection, so cutting a friend ends their requests too.
        let mut streams = JoinSet::new();
        loop {
            tokio::select! {
                accepted = conn.accept_bi() => {
                    let Ok((send, recv)) = accepted else { return Ok(()) };
                    streams.spawn(self.host.clone().serve_t3(friend, send, recv));
                }
                Some(_) = streams.join_next() => {}
            }
        }
    }
}
