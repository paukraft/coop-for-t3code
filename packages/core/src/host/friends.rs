//! What the proxy keeps per friend between their streams: the URLs T3 minted for them and the
//! limits on what they may hold open, run or make the host buffer at once. The limits hold for as
//! long as they are a friend, whatever else changes, so nothing they do resets them; all of it
//! is forgotten once they are removed. Their minted URLs are forgotten too while they are held
//! off (paused, or hiding what I share). The store is watched for that, which can miss a pause
//! undone at once; what survives then still reaches nothing the share does not cover, since
//! every minted URL is checked against the grant of the moment it is fetched.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use coop_policy::MintedUrls;
use coop_policy::rpc::MAX_CLIENT_FRAME_BYTES;
use iroh::EndpointId;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::grant;
use crate::store::State;

/// Concurrent `coop/t3/1` streams (requests and sockets) per friend. T3 Code keeps a few
/// sockets and a handful of requests open; more is a misbehaving peer.
const MAX_STREAMS: usize = 64;
/// Bytes of socket frames from one friend buffered at once, across all their sockets: a frame
/// is only read once its size fits, and holds its share until it was judged. Larger frames are
/// never buffered (see `socket`).
const FRAME_BUDGET: usize = 2 * MAX_CLIENT_FRAME_BYTES;
/// Answers buffered at once for rewriting (shell snapshots run to several MB). T3 Code fetches
/// these once per connect.
const MAX_REWRITES: usize = 2;
/// Agents' tool calls run at once per friend. Enough for agents to wait on a few chats (T3 holds
/// a `t3_thread_wait` up to 45 s) while they and their subagents go on reading.
const MAX_TOOL_CALLS: usize = 8;
/// Tool calls waiting for one of those; more are turned away at once (429, which the friend's
/// T3 Code reports to its agent and which ends nothing).
///
/// What a friend's tool calls make the host hold at worst: waiting calls nothing (their bodies
/// stay unread, in their streams' transport windows); each running call its body while it is
/// read and then its forwarded request, serialized (each at most `MAX_MCP_REQUEST`, 1 MiB),
/// 8 × 2 MiB = 16 MiB; and parsing a call, buffering T3's answer (at most 16 MiB), judging it
/// and writing the reply only within one of the [`MAX_REWRITES`] turns shared with rewritten
/// HTTP answers, each turn one such buffer and the JSON tree judging builds from it.
const MAX_WAITING_TOOL_CALLS: usize = 8;

#[derive(Debug, Default)]
pub(super) struct Friends(Mutex<HashMap<EndpointId, Arc<Friend>>>);

#[derive(Debug)]
pub(super) struct Friend {
    id: EndpointId,
    minted: Mutex<MintedUrls>,
    streams: Arc<Semaphore>,
    frames: Arc<Semaphore>,
    rewrites: Arc<Semaphore>,
    tool_calls: Arc<Semaphore>,
    /// Tool calls running or waiting to.
    admitted: Arc<Semaphore>,
}

impl Friends {
    pub(super) fn get(&self, id: EndpointId) -> Arc<Friend> {
        self.lock()
            .entry(id)
            .or_insert_with(|| {
                Arc::new(Friend {
                    id,
                    minted: Mutex::default(),
                    streams: Arc::new(Semaphore::new(MAX_STREAMS)),
                    frames: Arc::new(Semaphore::new(FRAME_BUDGET)),
                    rewrites: Arc::new(Semaphore::new(MAX_REWRITES)),
                    tool_calls: Arc::new(Semaphore::new(MAX_TOOL_CALLS)),
                    admitted: Arc::new(Semaphore::new(MAX_TOOL_CALLS + MAX_WAITING_TOOL_CALLS)),
                })
            })
            .clone()
    }

    /// Forgets everyone `state` no longer has as a friend, and the minted URLs of those it
    /// holds off ([`grant::held_off`]).
    pub(super) fn sync(&self, state: &State) {
        self.lock().retain(|id, kept| match state.friends.get(id) {
            None => false,
            Some(friend) => {
                if grant::held_off(friend) {
                    *kept.minted() = MintedUrls::default();
                }
                true
            }
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<EndpointId, Arc<Friend>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Friend {
    /// Their QUIC-verified endpoint id.
    pub(super) fn id(&self) -> EndpointId {
        self.id
    }

    /// A slot for one more stream, unless the friend already has too many open.
    pub(super) fn stream(&self) -> Option<OwnedSemaphorePermit> {
        self.streams.clone().try_acquire_owned().ok()
    }

    /// Room to buffer a socket frame of `len` bytes (at most [`MAX_CLIENT_FRAME_BYTES`]), once
    /// there is.
    pub(super) async fn frame(&self, len: usize) -> OwnedSemaphorePermit {
        let len = u32::try_from(len).expect("frames are at most MAX_CLIENT_FRAME_BYTES");
        self.frames
            .clone()
            .acquire_many_owned(len)
            .await
            .expect("the budget is never closed")
    }

    /// A turn to buffer an answer for rewriting, once there is one.
    pub(super) async fn rewrite(&self) -> OwnedSemaphorePermit {
        self.rewrites
            .clone()
            .acquire_owned()
            .await
            .expect("the slots are never closed")
    }

    /// Room for one more tool call, running or waiting, unless the friend has too many.
    pub(super) fn admit_tool_call(&self) -> Option<OwnedSemaphorePermit> {
        self.admitted.clone().try_acquire_owned().ok()
    }

    /// A turn to run an admitted tool call, once there is one.
    pub(super) async fn tool_call(&self) -> OwnedSemaphorePermit {
        self.tool_calls
            .clone()
            .acquire_owned()
            .await
            .expect("the slots are never closed")
    }

    pub(super) fn minted(&self) -> std::sync::MutexGuard<'_, MintedUrls> {
        self.minted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Friend as Stored;
    use chrono::Utc;
    use iroh::SecretKey;

    #[test]
    fn limits_hold_while_held_off_and_go_with_the_friend() {
        let max = SecretKey::generate().public();
        let mut state = State::default();
        state
            .friends
            .insert(max, Stored::new("Max".into(), Utc::now()));
        let friends = Friends::default();
        let kept = friends.get(max);
        let held: Vec<_> = (0..MAX_STREAMS).map_while(|_| kept.stream()).collect();
        assert_eq!(held.len(), MAX_STREAMS);

        // They hide what I share, then rename themselves: each a store change.
        let friend = state.friends.get_mut(&max).unwrap();
        friend.hidden_by_peer = true;
        friends.sync(&state);
        state.friends.get_mut(&max).unwrap().name = "Max 2".into();
        friends.sync(&state);
        let again = friends.get(max);
        assert!(Arc::ptr_eq(&kept, &again), "the same limits");
        assert!(again.stream().is_none(), "no fresh budget");

        state.friends.clear();
        friends.sync(&state);
        assert!(
            !Arc::ptr_eq(&kept, &friends.get(max)),
            "forgotten once removed"
        );
    }
}
