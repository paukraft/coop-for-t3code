//! The control session on one control stream (framing in [`crate::wire::control`]), and the
//! handler that hands accepted control connections to the connection manager.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval, timeout};

use crate::pair::clean_text;
use crate::peers::Peers;
use crate::transport::Transport;
use crate::wire::control::{ControlMessage, PeerState, SessionInfo};
use crate::wire::{read_frame_or_end, write_frame};

const HEARTBEAT: Duration = Duration::from_secs(5);
/// Nothing heard for this long and the peer counts as gone.
const SILENCE: Duration = Duration::from_secs(15);
/// Most shared ports, project titles and sessions taken from one peer; the rest of a longer
/// list is ignored.
const MAX_SHARED_PORTS: usize = 64;
const MAX_PROJECTS: usize = 64;
const MAX_SESSIONS: usize = 64;
/// Longest port label, project title or session name kept from a peer.
const MAX_TITLE_CHARS: usize = 80;
/// Longest session id kept from a peer (ours are 43 characters); a session with a longer one
/// is ignored.
const MAX_SESSION_ID_CHARS: usize = 64;

/// Pushes `local` (now and on every change) and whatever `outbox` holds, and reports every
/// state, knock and leave the peer sends (states bounded, see [`bounded`]), until either side fails,
/// ends the stream or goes silent.
pub(crate) async fn session(
    mut send: SendStream,
    mut recv: RecvStream,
    mut local: watch::Receiver<PeerState>,
    outbox: &mut mpsc::Receiver<ControlMessage>,
    mut on_remote: impl FnMut(ControlMessage),
) -> anyhow::Result<()> {
    tokio::select! {
        result = push(&mut send, &mut local, outbox) => result,
        result = listen(&mut recv, &mut on_remote) => result,
    }
}

async fn push(
    send: &mut SendStream,
    local: &mut watch::Receiver<PeerState>,
    outbox: &mut mpsc::Receiver<ControlMessage>,
) -> anyhow::Result<()> {
    let mut heartbeat = interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // Bounded as the peer bounds it, so a long state still fits in a frame.
        let state = bounded(local.borrow_and_update().clone());
        write_frame(send, &ControlMessage::State(state)).await?;
        heartbeat.reset();
        loop {
            tokio::select! {
                changed = local.changed() => {
                    changed.map_err(|_| anyhow!("local state closed"))?;
                    break;
                }
                _ = heartbeat.tick() => write_frame(send, &ControlMessage::Heartbeat).await?,
                Some(message) = outbox.recv() => write_frame(send, &message).await?,
            }
        }
    }
}

async fn listen(
    recv: &mut RecvStream,
    on_remote: &mut impl FnMut(ControlMessage),
) -> anyhow::Result<()> {
    loop {
        let message = timeout(SILENCE, read_frame_or_end(recv))
            .await
            .map_err(|_| anyhow!("peer went silent"))??;
        match message {
            None => bail!("peer ended the control stream"),
            Some(ControlMessage::State(state)) => on_remote(ControlMessage::State(bounded(state))),
            Some(message @ (ControlMessage::Knock { .. } | ControlMessage::Leave { .. })) => {
                on_remote(message)
            }
            Some(ControlMessage::Heartbeat | ControlMessage::Unknown) => {}
        }
    }
}

/// `state` with its lists capped and the text the UI shows cleaned (see [`clean_text`]);
/// sessions and invites once each.
fn bounded(mut state: PeerState) -> PeerState {
    let clean = |text: &mut String| *text = clean_text(text, MAX_TITLE_CHARS);
    state.ports.truncate(MAX_SHARED_PORTS);
    for port in &mut state.ports {
        port.project_title
            .iter_mut()
            .chain(&mut port.label)
            .for_each(clean);
    }
    state.projects.truncate(MAX_PROJECTS);
    state.projects.iter_mut().for_each(clean);
    state.projects.retain(|title| !title.is_empty());
    bound_sessions(&mut state.sessions);
    bound_sessions(&mut state.invites);
    state
}

/// `sessions` capped, their names cleaned, each once (by id, the first of a repeated one).
fn bound_sessions(sessions: &mut Vec<SessionInfo>) {
    sessions.truncate(MAX_SESSIONS);
    for session in sessions.iter_mut() {
        session.name = clean_text(&session.name, MAX_TITLE_CHARS);
    }
    let mut ids = HashSet::new();
    sessions.retain(|session| {
        let id = session.id.chars().count();
        id > 0
            && id <= MAX_SESSION_ID_CHARS
            && !session.name.is_empty()
            && ids.insert(session.id.clone())
    });
}

#[derive(Debug)]
pub(crate) struct ControlHandler {
    pub(crate) transport: Arc<Transport>,
    pub(crate) peers: Arc<Peers>,
}

impl ProtocolHandler for ControlHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if self.transport.admit(&conn) {
            self.peers.deliver_control(conn);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::control::SharedPort;

    #[test]
    fn peer_text_is_bounded_and_cleaned() {
        let state = bounded(PeerState {
            ports: vec![
                SharedPort {
                    label: Some("vite\u{202E}etiv\n".into()),
                    project_title: Some("x".repeat(200)),
                    ..Default::default()
                };
                MAX_SHARED_PORTS + 1
            ],
            projects: vec!["  cool-game\u{2066} ".into(), "\u{200F}".into()],
            ..Default::default()
        });
        assert_eq!(state.ports.len(), MAX_SHARED_PORTS);
        assert_eq!(state.ports[0].label.as_deref(), Some("viteetiv"));
        assert_eq!(
            state.ports[0].project_title.as_ref().unwrap().len(),
            MAX_TITLE_CHARS
        );
        assert_eq!(state.projects, ["cool-game"]);
    }

    #[test]
    fn peer_sessions_are_bounded_and_cleaned() {
        let session = |id: &str, name: &str| SessionInfo {
            id: id.into(),
            name: name.into(),
            live: true,
            ..Default::default()
        };
        let mut sessions = vec![
            session("b", " Jam\u{202E}\n"),
            session("a", "Game night"),
            session("", "no id"),
            session(&"x".repeat(MAX_SESSION_ID_CHARS + 1), "long id"),
            session("c", "\u{2066}"),
            session("d", &"y".repeat(200)),
        ];
        sessions.extend((0..MAX_SESSIONS).map(|i| session(&format!("e{i}"), "late")));
        let state = bounded(PeerState {
            sessions,
            ..Default::default()
        });
        let kept: Vec<(&str, usize)> = state
            .sessions
            .iter()
            .map(|session| (session.id.as_str(), session.name.chars().count()))
            .collect();
        assert_eq!(
            &kept[..4],
            [("b", 3), ("a", 10), ("d", MAX_TITLE_CHARS), ("e0", 4)]
        );
        assert_eq!(state.sessions[0].name, "Jam");
        assert_eq!(state.sessions.len(), 3 + MAX_SESSIONS - 6, "capped first");
    }

    #[test]
    fn an_oversized_state_fits_in_a_frame_once_bounded() {
        let long = "x".repeat(1000);
        let session = SessionInfo {
            id: "s".repeat(43),
            name: long.clone(),
            ..Default::default()
        };
        let state = PeerState {
            ports: vec![
                SharedPort {
                    port: 5173,
                    project_id: Some("p".repeat(36)),
                    project_title: Some(long.clone()),
                    thread_id: Some("t".repeat(36)),
                    label: Some(long.clone()),
                };
                1000
            ],
            projects: vec![long.clone(); 1000],
            sessions: (0..1000)
                .map(|i| SessionInfo {
                    id: format!("{i:043}"),
                    ..session.clone()
                })
                .collect(),
            invites: vec![session; 1000],
            ..Default::default()
        };
        let frame = |state| {
            serde_json::to_vec(&ControlMessage::State(state))
                .unwrap()
                .len()
        };
        assert!(frame(state.clone()) > crate::wire::MAX_HEADER);
        assert!(frame(bounded(state)) <= crate::wire::MAX_HEADER);
    }

    #[test]
    fn a_session_shows_once() {
        let session = |id: &str, name: &str| SessionInfo {
            id: id.into(),
            name: name.into(),
            live: false,
            ..Default::default()
        };
        let state = bounded(PeerState {
            sessions: vec![
                session("s", "Jam"),
                session("t", "Art"),
                session("s", "Also jam"),
            ],
            ..Default::default()
        });
        let kept: Vec<(&str, &str)> = state
            .sessions
            .iter()
            .map(|session| (session.id.as_str(), session.name.as_str()))
            .collect();
        assert_eq!(kept, [("s", "Jam"), ("t", "Art")]);
    }

    #[test]
    fn invites_are_bounded_as_sessions() {
        let invite = |id: &str, name: &str| SessionInfo {
            id: id.into(),
            name: name.into(),
            live: false,
            ..Default::default()
        };
        let state = bounded(PeerState {
            invites: vec![
                invite("s", " Jam\u{202E}"),
                invite("", "x"),
                invite("s", "Again"),
            ],
            ..Default::default()
        });
        assert_eq!(state.invites, [invite("s", "Jam")]);
    }
}
