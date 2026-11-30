//! Host policy proxy: a friend's T3 Code reaches this machine's T3 Code server
//! only through here. Every decision and rewrite comes from [`coop_policy`]; this module carries
//! them out:
//! - [`mirror`]: the host's own state ([`coop_policy::World`]), fed by this app's owner-level
//!   subscriptions on the local server. While there is none the proxy fails closed.
//! - [`http`] and [`socket`]: one `coop/t3/1` stream each, judged with the friend's current
//!   [`coop_policy::Grant`] ([`grant::effective`]) and forwarded with this app's own session
//!   ([`upstream`]); the friend's credentials never reach T3 Code, the session never leaves.
//!   The policy says which requests carry the session; of those, only the ones the guest proxy
//!   marks as its own client's ([`crate::wire::t3::Access::Client`]) get it.
//!   Judging runs off the async workers on an immutable snapshot of the mirror.
//! - [`mcp`]: agents' tool calls, which only the guest proxy's agent link sends
//!   ([`crate::wire::t3::Access::Link`]) and which reach nothing else; run in this app's own MCP
//!   session on T3 Code, under its own MCP credential.
//! - Offers and tunnels: [`coop_policy::Policy::advertised_ports`] and `tunnel_target`, refreshed
//!   when the mirror changes what they read. Which ports are dev servers of which project is
//!   the host's own scan's call ([`servers`]), not T3 Code's.
//!
//! The friend is always the stream's QUIC-verified endpoint id. Their grant is their forever
//! share joined with the live sessions they are in. A friend held off ([`grant::held_off`]:
//! paused, or hiding what I share with their "Show in T3 Code" off) is served as a friend with
//! nothing shared: they are offered the base scopes alone, so their T3 Code keeps its token and
//! connection, and gets an empty environment (no projects, chats, ports, tools, nor anything of
//! the host's server) and so drops what it had cached; nothing they ask is allowed.

mod friends;
pub(crate) mod grant;
mod http;
mod mcp;
mod mirror;
mod servers;
mod socket;
mod upstream;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::anyhow;
use coop_policy::{Event, Grant, Identity, Policy, ProjectId, ThreadId, World, effective_scopes};
use futures_util::future::BoxFuture;
use iroh::EndpointId;
use iroh::endpoint::{RecvStream, SendStream};
use tokio::sync::watch;
use tokio::time::timeout;

use self::friends::{Friend, Friends};
use self::mirror::Mirror;
use self::upstream::Upstream;
use crate::seams::{Host, HostContext, Offer, ProjectInfo, ThreadInfo, TunnelTarget};
use crate::store::{State, Store};
use crate::task::AbortOnDrop;
use crate::wire::control::SharedPort;
use crate::wire::read_frame;
use crate::wire::t3::T3Request;

/// A stream that has not said what it wants by then is dropped. The guest proxy sends the header
/// as it opens the stream, and the stream only reaches the host once something was sent.
const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the answer to a chat's creation waits for the mirror to have the chat. T3 Code
/// usually reports it within 100 ms.
const CREATED_MIRRORED_TIMEOUT: Duration = Duration::from_secs(5);

pub struct HostProxy {
    local_id: EndpointId,
    store: Store,
    mirror: Arc<Mirror>,
    upstream: Arc<Upstream>,
    tools: mcp::Client,
    friends: Arc<Friends>,
    _tasks: [AbortOnDrop; 3],
}

impl HostProxy {
    /// Starts following the local T3 Code server. Must run inside the node's runtime.
    pub fn new(ctx: HostContext) -> Self {
        let mirror = Arc::new(Mirror::new(ctx.refresh));
        let upstream = Arc::new(Upstream::new(ctx.t3.clone()));
        let tools = mcp::Client::new(ctx.t3.clone());
        let friends = Arc::new(Friends::default());
        let tasks = [
            AbortOnDrop::spawn(mirror::run(
                mirror.clone(),
                upstream.clone(),
                ctx.t3.clone(),
                ctx.connection,
            )),
            AbortOnDrop::spawn(servers::run(mirror.clone(), ctx.store.subscribe(), ctx.t3)),
            AbortOnDrop::spawn(forget_removed(friends.clone(), ctx.store.subscribe())),
        ];
        Self {
            local_id: ctx.local_id,
            store: ctx.store,
            mirror,
            upstream,
            tools,
            friends,
            _tasks: tasks,
        }
    }

    /// What `friend` may do now ([`grant::effective`]).
    fn grant(&self, friend: EndpointId) -> Option<Grant> {
        self.store.read(|state| grant::effective(state, friend))
    }

    /// `f` under `grant` and the mirror; `None` while there is no mirror, or if `f` panicked
    /// (logged): either way the request is refused and nothing else is affected. Runs on the
    /// blocking pool: decisions may canonicalise paths, and filters walk snapshots of several MB.
    async fn judge<R: Send + 'static>(
        &self,
        grant: Grant,
        f: impl FnOnce(&Policy) -> R + Send + 'static,
    ) -> Option<R> {
        let world = self.mirror.world()?;
        match tokio::task::spawn_blocking(move || f(&Policy::new(&grant, &world))).await {
            Ok(judged) => Some(judged),
            Err(error) => {
                tracing::error!("judging a friend's request failed: {error}");
                None
            }
        }
    }

    /// How this host appears in `friend`'s T3 Code.
    fn identity(&self, friend: EndpointId) -> Identity {
        let label = self.store.read(|state| state.display_name.clone());
        Identity::new(self.local_id.as_bytes(), friend.as_bytes(), label)
    }

    /// Carries out what judging `friend`'s request or frame entailed, before its answer is
    /// delivered; `false` if a chat they created could not be recorded as theirs.
    async fn apply(&self, friend: &Friend, events: &[Event]) -> bool {
        for event in events {
            match event {
                Event::ThreadCreated {
                    project_id,
                    thread_id,
                } => {
                    if !self
                        .record_created(friend.id(), project_id, thread_id)
                        .await
                    {
                        return false;
                    }
                    // The friend may use the chat right away, and only mirrored chats are
                    // visible. It is theirs either way, so a late mirror fails nothing.
                    let mirrored = self.mirror.caught_up_with(thread_id);
                    let _ = timeout(CREATED_MIRRORED_TIMEOUT, mirrored).await;
                }
                Event::UrlMinted(minted) => friend.minted().insert(minted.clone()),
            }
        }
        true
    }

    /// Persists a chat `friend` created as theirs, whichever share let them; `false` if it could
    /// not be saved, also when the friend or the project is no longer shared.
    async fn record_created(
        &self,
        friend: EndpointId,
        project: &ProjectId,
        thread: &ThreadId,
    ) -> bool {
        let (store, project, thread) = (self.store.clone(), project.clone(), thread.clone());
        let saved = tokio::task::spawn_blocking(move || {
            store.update(|state| {
                grant::effective(state, friend)?.project(project.as_str())?;
                state
                    .friends
                    .get_mut(&friend)?
                    .created_threads
                    .entry(project.0)
                    .or_default()
                    .insert(thread);
                Some(())
            })
        })
        .await;
        match saved {
            Ok(Ok(Some(()))) => true,
            Ok(Ok(None)) => false,
            Ok(Err(error)) => {
                tracing::warn!("saving a chat {} created: {error:#}", friend.fmt_short());
                false
            }
            Err(error) => {
                tracing::error!("saving a chat {} created: {error}", friend.fmt_short());
                false
            }
        }
    }

    async fn serve(
        self: Arc<Self>,
        friend: EndpointId,
        mut send: SendStream,
        mut recv: RecvStream,
    ) {
        let state = self.friends.get(friend);
        let Some(_slot) = state.stream() else {
            http::respond(&mut send, 429, Some(&http::busy_body())).await;
            return;
        };
        let request =
            match timeout(REQUEST_HEADER_TIMEOUT, read_frame::<T3Request>(&mut recv)).await {
                Ok(Ok(request)) => request,
                Ok(Err(error)) => {
                    tracing::debug!("t3 stream from {}: {error}", friend.fmt_short());
                    return;
                }
                Err(_) => return,
            };
        match request {
            T3Request::Http {
                method,
                path_and_query,
                headers,
            } => {
                http::serve(
                    &self,
                    &state,
                    &method,
                    &path_and_query,
                    &headers,
                    send,
                    recv,
                )
                .await;
            }
            T3Request::WsOpen {
                path_and_query,
                headers,
            } => {
                if !http::from_client(&headers) {
                    let refused = http::unauthorized_body();
                    return http::respond(&mut send, 401, Some(&refused)).await;
                }
                socket::serve(&self, state, &path_and_query, send, recv).await;
            }
        }
    }
}

impl Host for HostProxy {
    fn offer(&self, grant: &Grant) -> Offer {
        let permissions = effective_scopes(grant);
        // Without a mirror only what needs none (ports shared by hand) is offered.
        let (world, none) = (self.mirror.world(), World::default());
        let policy = Policy::new(grant, world.as_deref().unwrap_or(&none));
        let projects = policy
            .shared_projects()
            .map(|project| project.title.clone())
            .collect();
        let ports = policy.advertised_ports();
        Offer {
            scopes: permissions
                .iter()
                .filter(|scope| scope.in_legacy_vocabulary())
                .map(|scope| scope.as_str().to_owned())
                .collect(),
            permissions: permissions
                .iter()
                .map(|scope| scope.as_str().to_owned())
                .collect(),
            ports: ports
                .into_iter()
                .map(|port| SharedPort {
                    port: port.port,
                    project_id: port.project_id.map(|id| id.0),
                    project_title: port.project_title,
                    thread_id: port.thread_id.map(|id| id.0),
                    label: Some(port.label),
                })
                .collect(),
            projects,
        }
    }

    /// A dev server is reached only on the sockets the scan attributed, and only while the
    /// same processes still hold them: a port another process took since is no dev server.
    fn authorize_tunnel(&self, grant: &Grant, port: u16) -> Option<TunnelTarget> {
        let (world, none) = (self.mirror.world(), World::default());
        match Policy::new(grant, world.as_deref().unwrap_or(&none)).tunnel_target(port)? {
            coop_policy::TunnelTarget::Any => Some(TunnelTarget::loopback(port)),
            coop_policy::TunnelTarget::Scanned(sockets) => {
                servers::still_held(&sockets).then(|| servers::target(&sockets))
            }
        }
    }

    fn serve_t3(
        self: Arc<Self>,
        friend: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture<'static, ()> {
        Box::pin(self.serve(friend, send, recv))
    }

    fn projects(&self) -> BoxFuture<'_, anyhow::Result<Vec<ProjectInfo>>> {
        let listing = self.mirror.world().map(|world| world.listing());
        Box::pin(async move {
            let listing = listing.ok_or_else(|| anyhow!("T3 Code is not connected"))?;
            Ok(listing
                .into_iter()
                .map(|project| ProjectInfo {
                    id: project.id.0,
                    title: project.title,
                    threads: project
                        .threads
                        .into_iter()
                        .map(|thread| ThreadInfo {
                            id: thread.id.0,
                            title: thread.title,
                            archived: thread.archived,
                        })
                        .collect(),
                })
                .collect())
        })
    }
}

/// Resolves once `friend`'s grant no longer is `grant` or more: they were removed or held off,
/// a share or session of theirs changed, started or stopped, other than by chats they started
/// (or the store is gone).
async fn narrowed(mut store: watch::Receiver<State>, friend: EndpointId, grant: Grant) {
    let _ = store
        .wait_for(|state| {
            grant::effective(state, friend)
                .is_none_or(|now| !grant.only_created_threads_added(&now))
        })
        .await;
}

/// Frees what is kept for friends who were removed, and the minted URLs of those held off.
async fn forget_removed(friends: Arc<Friends>, mut store: watch::Receiver<State>) {
    loop {
        friends.sync(&store.borrow_and_update());
        if store.changed().await.is_err() {
            return;
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}
