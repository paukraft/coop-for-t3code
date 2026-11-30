//! One friend WebSocket on `/ws`, between their T3 Code and the host's server.
//!
//! Requests reach T3 under ids the session hands out, never the friend's: T3 reads ids as
//! JavaScript numbers and keys its requests by them, so ids it would merge, or a friend's id
//! reused while T3 still answers an earlier request under it, could route one request's answer
//! through another's filter. Each forwarded request gets a fresh id; answers are matched by it
//! and carry the friend's id, as the friend sent it, back to them.

use super::failure;
use super::filter::{Effect, Filter};
use super::frame::{self, ClientMessage, MAX_SAFE_ID, Request, RequestId, ServerMessage};
use super::request::{Action, Guard, Mine, authorize};
use super::table::lookup;
use crate::grant::Grant;
use crate::identity::Identity;
use crate::ids::{ProjectId, ThreadId};
use crate::minted::MintedUrl;
use crate::policy::{Denial, Policy};
use crate::scope::Scope;
use serde_json::{Value, json};
use std::collections::HashMap;

/// More requests in flight than T3 Code ever keeps is abuse.
const MAX_PENDING: usize = 4096;

/// WebSocket close codes (RFC 6455 §7.4.1) the proxies send, on either side.
pub mod close_code {
    /// The proxy is going away (the friend was removed, or the app quits).
    pub const GOING_AWAY: u16 = 1001;
    pub const POLICY_VIOLATION: u16 = 1008;
    pub const MESSAGE_TOO_BIG: u16 = 1009;
    pub const INTERNAL_ERROR: u16 = 1011;
    /// T3 Code reconnects at once and resyncs.
    pub const SERVICE_RESTART: u16 = 1012;
}

/// Why the glue must close the friend's socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Close {
    pub code: u16,
    pub reason: &'static str,
}

impl Close {
    /// The friend broke the protocol.
    pub const VIOLATION: Close = Close {
        code: close_code::POLICY_VIOLATION,
        reason: "protocol violation",
    };
    /// The friend sent a frame too large to read that is no request.
    pub const TOO_BIG: Close = Close {
        code: close_code::MESSAGE_TOO_BIG,
        reason: "message too big",
    };
    /// The host's server sent something the proxy cannot filter.
    pub const UPSTREAM: Close = Close {
        code: close_code::INTERNAL_ERROR,
        reason: "upstream protocol error",
    };
    /// The share changed: T3 Code reconnects at once ("service restart") and resyncs.
    pub const RESYNC: Close = Close {
        code: close_code::SERVICE_RESTART,
        reason: "sharing changed",
    };
}

/// Things the glue must act on, before it delivers this output's client frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The friend created this thread; persist it into the grant's `created_threads`.
    ThreadCreated {
        project_id: ProjectId,
        thread_id: ThreadId,
    },
    /// T3 signed this URL for the friend; let the HTTP policy serve it (`MintedUrls::insert`).
    UrlMinted(MintedUrl),
}

#[derive(Debug, Default, PartialEq)]
pub struct Output {
    /// Frames for the host's T3 server, in order.
    pub upstream: Vec<String>,
    /// Frames for the friend's client, in order.
    pub client: Vec<String>,
    pub events: Vec<Event>,
    /// Set when the socket must close after the frames above are sent.
    pub close: Option<Close>,
}

struct Pending {
    /// The id the friend gave the request.
    client_id: RequestId,
    filter: Filter,
    guard: Guard,
    /// `LocalServers` only: T3's last list, as it sent it and as the friend got it. T3 sends a
    /// list only when it changed, so [`Session::on_world`] sends it again when what the friend
    /// may see of it changed.
    servers: Option<(Value, Value)>,
    /// Chunks the session sent the friend on its own: T3 must not get their acks.
    own_chunks: usize,
}

impl Pending {
    /// Sends the friend a chunk of the session's own.
    fn send_own(&mut self, value: Value, out: &mut Output) {
        self.own_chunks += 1;
        out.down(frame::chunk(&self.client_id, vec![value]));
    }
}

pub struct Session {
    identity: Identity,
    split_frames: bool,
    /// Requests forwarded to T3, by the id the session gave them there.
    pending: HashMap<RequestId, Pending>,
    /// The friend's ids of those requests → the session's.
    upstream_ids: HashMap<RequestId, RequestId>,
    next_upstream_id: u64,
    mine: Mine,
    /// The grant the last frame was judged by.
    grant: Option<Grant>,
}

impl Session {
    /// `split_frames`: the friend's client reads frames in parts (`HttpDecision::WebSocket`).
    pub fn new(identity: Identity, split_frames: bool) -> Session {
        Session {
            identity,
            split_frames,
            pending: HashMap::new(),
            upstream_ids: HashMap::new(),
            next_upstream_id: 0,
            mine: Mine::default(),
            grant: None,
        }
    }

    /// What the friend may see changed with no frame (the host's dev servers, or the grant):
    /// server lists already sent are sent again where they now differ.
    pub fn on_world(&mut self, policy: &Policy) -> Output {
        let mut out = Output::default();
        self.note_grant(policy.grant, &mut out);
        if out.close.is_some() {
            return out;
        }
        for pending in self.pending.values_mut() {
            let Some((raw, sent)) = &mut pending.servers else {
                continue;
            };
            let Some(now) = pending
                .filter
                .chunk(policy, &self.identity, vec![raw.clone()])
                .pop()
            else {
                continue;
            };
            if now != *sent {
                *sent = now.clone();
                pending.send_own(now, &mut out);
            }
        }
        self.split(out)
    }

    /// A text frame from the friend's client. Reusing the id of a request still in flight is a
    /// protocol violation.
    pub fn on_client_frame(&mut self, policy: &Policy, text: &str) -> Output {
        let mut out = Output::default();
        self.note_grant(policy.grant, &mut out);
        if let Err(close) = self.client_frame(policy, text, &mut out) {
            out.close = Some(close);
        }
        self.split(out)
    }

    /// A text frame from the friend's client larger than [`frame::MAX_CLIENT_FRAME_BYTES`], of
    /// which only its first bytes were read ([`frame::OVERSIZED_PREFIX_BYTES`]). The request it
    /// opens with is refused and the socket stays open; anything else closes it.
    pub fn on_oversized_client_frame(&mut self, policy: &Policy, prefix: &[u8]) -> Output {
        let mut out = Output::default();
        self.note_grant(policy.grant, &mut out);
        match frame::oversized_request_id(prefix) {
            Some(id) if !self.upstream_ids.contains_key(&id) => {
                out.down(frame::exit_denied(&id, &Denial::too_large()));
            }
            _ => out.close = Some(Close::TOO_BIG),
        }
        self.split(out)
    }

    /// The grant changed with no frame: closes the socket for it, or reloads the shells that
    /// miss a chat it made the friend's.
    pub fn on_grant(&mut self, grant: &Grant) -> Output {
        let mut out = Output::default();
        self.note_grant(grant, &mut out);
        self.split(out)
    }

    /// Why the socket must close if the grant is now `grant`. Changes nothing, so
    /// [`Session::on_grant`] or the next frame still acts on the change.
    pub fn closes_for(&self, grant: &Grant) -> Option<Close> {
        self.grant
            .as_ref()
            .is_some_and(|old| !old.only_created_threads_added(grant))
            .then_some(Close::RESYNC)
    }

    /// A text frame from the host's T3 server.
    pub fn on_server_frame(&mut self, policy: &Policy, text: &str) -> Output {
        let mut out = Output::default();
        self.note_grant(policy.grant, &mut out);
        match frame::parse_server_frame(text) {
            Ok(messages) => {
                for message in messages {
                    self.on_server_message(policy, message, &mut out);
                }
            }
            Err(_) => out.close = Some(Close::UPSTREAM),
        }
        self.split(out)
    }

    fn client_frame(&mut self, policy: &Policy, text: &str, out: &mut Output) -> Result<(), Close> {
        let messages = frame::parse_client_frame(text).map_err(|_| Close::VIOLATION)?;
        for message in messages {
            match message {
                ClientMessage::Request(request) => self.on_request(policy, request, out)?,
                // Acks and interrupts for requests already answered here, or never made, go
                // nowhere.
                ClientMessage::Ack(id) => {
                    let Some(upstream) = self.upstream_ids.get(&id) else {
                        continue;
                    };
                    match self.pending.get_mut(upstream) {
                        Some(pending) if pending.own_chunks > 0 => pending.own_chunks -= 1,
                        _ => out.up(frame::ack(upstream)),
                    }
                }
                ClientMessage::Interrupt(id) => {
                    if let Some(upstream) = self.upstream_ids.get(&id) {
                        out.up(frame::interrupt(upstream));
                    }
                }
                ClientMessage::Ping => out.up(json!({"_tag": "Ping"})),
                ClientMessage::Eof => out.up(json!({"_tag": "Eof"})),
            }
        }
        Ok(())
    }

    fn on_request(
        &mut self,
        policy: &Policy,
        mut request: Request,
        out: &mut Output,
    ) -> Result<(), Close> {
        if self.upstream_ids.contains_key(&request.id) || self.pending.len() >= MAX_PENDING {
            return Err(Close::VIOLATION);
        }
        let decision = match lookup(&request.tag) {
            Some(rpc) => authorize(policy, rpc, &mut request.payload, &self.mine),
            None => Err(Denial::unavailable(Scope::EnvironmentMaintain)),
        };
        match decision {
            Ok(Action::Forward { filter, guard }) => {
                let upstream = self.next_upstream_id()?;
                out.up(frame::request(&upstream, &request));
                self.upstream_ids
                    .insert(request.id.clone(), upstream.clone());
                let client_id = request.id;
                self.pending.insert(
                    upstream,
                    Pending {
                        client_id,
                        filter,
                        guard,
                        servers: None,
                        own_chunks: 0,
                    },
                );
            }
            Ok(Action::Answer(value)) => out.down(frame::exit_success(&request.id, value)),
            Ok(Action::Stream(values)) => {
                out.down(frame::chunk(&request.id, values));
                out.down(frame::exit_success(&request.id, Value::Null));
            }
            Err(denial) => out.down(frame::exit_denied(&request.id, &denial)),
        }
        Ok(())
    }

    /// Ids T3 reads exactly and never sees twice on this socket.
    fn next_upstream_id(&mut self) -> Result<RequestId, Close> {
        let id = self.next_upstream_id;
        if id > MAX_SAFE_ID {
            return Err(Close::VIOLATION);
        }
        self.next_upstream_id += 1;
        Ok(RequestId::Number(id))
    }

    /// Forgets a request: its ids are free and whatever T3 still sends for it goes nowhere.
    fn finish(&mut self, upstream: &RequestId) -> Option<Pending> {
        let pending = self.pending.remove(upstream)?;
        self.upstream_ids.remove(&pending.client_id);
        Some(pending)
    }

    fn on_server_message(&mut self, policy: &Policy, message: ServerMessage, out: &mut Output) {
        match message {
            ServerMessage::Pong => out.down(frame::pong()),
            // Socket-level failures end every request in flight; their detail is T3's.
            ServerMessage::Defect(_) | ServerMessage::ProtocolError(_) => {
                self.pending.clear();
                self.upstream_ids.clear();
                out.down(frame::defect());
            }
            ServerMessage::Chunk { id, values } => self.on_chunk(policy, id, values, out),
            ServerMessage::Exit { id, exit } => self.on_exit(policy, id, exit, out),
        }
    }

    fn on_chunk(&mut self, policy: &Policy, id: RequestId, values: Vec<Value>, out: &mut Output) {
        let Some(pending) = self.pending.get_mut(&id) else {
            return;
        };
        if let Err(denial) = pending.guard.check(policy) {
            if let Some(pending) = self.finish(&id) {
                out.up(frame::interrupt(&id));
                out.down(frame::exit_denied(&pending.client_id, &denial));
            }
            return;
        }
        let raw = matches!(pending.filter, Filter::LocalServers)
            .then(|| values.last().cloned())
            .flatten();
        let values = pending.filter.chunk(policy, &self.identity, values);
        if let (Some(raw), Some(sent)) = (raw, values.last()) {
            pending.servers = Some((raw, sent.clone()));
        }
        if values.is_empty() {
            // T3 waits for the client to acknowledge each chunk; the client never saw this one.
            out.up(frame::ack(&id));
        } else {
            out.down(frame::chunk(&pending.client_id, values));
        }
    }

    fn on_exit(&mut self, policy: &Policy, id: RequestId, mut exit: Value, out: &mut Output) {
        let Some(pending) = self.finish(&id) else {
            return;
        };
        let client_id = &pending.client_id;
        if let Err(denial) = pending.guard.check(policy) {
            out.down(frame::exit_denied(client_id, &denial));
            return;
        }
        if !frame::is_success(&exit) {
            out.down(frame::exit(client_id, failure::failure(policy, &exit)));
            return;
        }
        let mut value = exit["value"].take();
        match pending.filter.success(policy, &self.identity, &mut value) {
            Ok(effects) => {
                for effect in effects {
                    match effect {
                        Effect::Created { project, thread } => {
                            out.events.push(Event::ThreadCreated {
                                project_id: project,
                                thread_id: thread,
                            })
                        }
                        Effect::Minted {
                            url,
                            expires_at_ms,
                            page,
                        } => out.events.push(Event::UrlMinted(MintedUrl::new(
                            url,
                            expires_at_ms,
                            pending.guard.clone(),
                            page,
                        ))),
                        Effect::Uploading { attachment_id } => {
                            self.mine.uploads.insert(attachment_id);
                        }
                        Effect::Worktree { project, path } => {
                            self.mine.worktrees.insert(path, project);
                        }
                        Effect::Orphaned(orphan) => {
                            self.mine.orphans.insert(orphan.path.clone(), orphan);
                        }
                    }
                }
                out.down(frame::exit_success(client_id, value));
            }
            Err(denial) => out.down(frame::exit_denied(client_id, &denial)),
        }
    }

    /// Requests are re-judged by every new grant as they come; a changed share also needs the
    /// client to resync what it already shows. The friend's own new threads don't, except that
    /// a shell one was withheld from reloads: at `snapshot-required` T3's client loads a new
    /// snapshot and subscribes again on the same socket.
    fn note_grant(&mut self, grant: &Grant, out: &mut Output) {
        if self.grant.as_ref() == Some(grant) {
            return;
        }
        out.close = self.closes_for(grant);
        self.grant = Some(grant.clone());
        if out.close.is_some() {
            return;
        }
        for pending in self.pending.values_mut() {
            if let Filter::Shell(view) = &mut pending.filter
                && view.missed(grant)
            {
                pending.send_own(json!({"kind": "snapshot-required"}), out);
            }
        }
    }

    fn split(&self, mut out: Output) -> Output {
        if self.split_frames {
            out.client = out
                .client
                .into_iter()
                .flat_map(frame::split_frame)
                .collect();
        }
        out
    }
}

impl Output {
    fn up(&mut self, message: Value) {
        self.upstream.push(message.to_string());
    }

    fn down(&mut self, message: Value) {
        self.client.push(message.to_string());
    }
}
