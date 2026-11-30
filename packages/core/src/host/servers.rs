//! The host's own dev-server discovery: which local TCP listeners run inside which shared
//! project. T3 Code's discovered servers can't decide that: on Windows it does not tie an
//! agent's servers to its thread, and on macOS and Linux it ties anything an agent's shell
//! launched to that thread.
//!
//! A scan lists the TCP sockets listening on loopback or any address (not privileged ports)
//! with their process, its command line, and the working directory of it and of its nearest
//! ancestors, and tells whether the process is a T3 Code session: T3's server (the process
//! listening on its port) or one the server started directly, a provider's agent or a
//! terminal's shell. [`coop_policy::attribute`] places the listeners in projects and asks the
//! scan to [`probe`] each one that would count: a debugger or a browser's DevTools answering
//! there is never shared. The mirror carries the result into the world every offer and tunnel
//! is judged with.
//!
//! Scans run only while a project is shared: with a friend who is not held off (by their forever
//! share or a live session), or by a live session at all. Every [`OFFER_INTERVAL`] while a
//! friend may reach dev servers, every [`HINT_INTERVAL`] while only the host's sharing sheets
//! show them, and promptly once T3 Code's roots, worktrees or own server list change. A scan takes a few milliseconds, plus a probe of each listener seen
//! for the first time. One that fails is retried with backoff; meanwhile nothing is shared.
//! Everything read stays on this machine; friends get only what the policy advertises.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use coop_policy::{Listener, Probe, Socket, attribute};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tokio::sync::watch;
use tokio::time::{sleep, sleep_until};

use super::grant;
use super::mirror::Mirror;
use crate::seams::TunnelTarget;
use crate::store::State;
use crate::t3local::T3Local;

/// How often dev servers are looked for while a friend may reach them.
const OFFER_INTERVAL: Duration = Duration::from_secs(2);
/// How often while only the host's sharing sheet lists them.
const HINT_INTERVAL: Duration = Duration::from_secs(15);
/// The least time between two scans, however often something changes.
const MIN_GAP: Duration = Duration::from_millis(500);
/// Backoff after a failed scan.
const MIN_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// How many ancestors of a listening process count (`npm` → `sh` → `node`, or `cmd` on Windows).
const MAX_ANCESTORS: usize = 3;
/// Below this a port is privileged on unix, and on Windows held by the system.
const FIRST_UNPRIVILEGED: u16 = 1024;
/// How long a probe waits for a listener to answer.
const PROBE_TIMEOUT: Duration = Duration::from_millis(400);
/// A listener that gave no telling answer is asked again after this.
const PROBE_RETRY: Duration = Duration::from_secs(10);
/// What the probe asks: inspectors and browsers' DevTools describe themselves here.
const HTTP_PROBE: &[u8] = b"GET /json/version HTTP/1.0\r\nHost: localhost\r\n\r\n";
/// What a JDWP debugger echoes when a client opens with it.
const JDWP_HANDSHAKE: &[u8] = b"JDWP-Handshake";
/// Words in an answer that only debuggers' discovery endpoints send.
const DEBUGGER_ANSWERS: [&str; 4] = [
    "websocketdebuggerurl",
    "devtoolsfrontendurl",
    "protocol-version",
    "v8-version",
];
/// The most of an answer a probe reads.
const MAX_ANSWER: u64 = 8 * 1024;

/// Keeps the mirror's dev servers current while anything is shared; clears them otherwise.
pub(super) async fn run(mirror: Arc<Mirror>, mut store: watch::Receiver<State>, t3: T3Local) {
    let mut scanner: Option<Scanner> = None;
    let mut retry = MIN_RETRY;
    loop {
        let interval = cadence(&store.borrow_and_update());
        let started = tokio::time::Instant::now();
        let (Some(interval), Some(world)) = (interval, mirror.world()) else {
            mirror.set_dev_servers(Vec::new());
            tokio::select! {
                changed = store.changed() => if changed.is_err() { return },
                () = mirror.places_changed() => {}
            }
            continue;
        };
        let current = scanner.take();
        let t3 = t3.clone();
        // Reading every process's sockets, resolving paths and probing: off the async workers.
        let scanned = tokio::task::spawn_blocking(move || {
            let mut scanner = match current {
                Some(scanner) => scanner,
                None => match Scanner::new(t3) {
                    Ok(scanner) => scanner,
                    Err(error) => return (None, Err(error)),
                },
            };
            let servers = scanner
                .scan()
                .map(|listeners| attribute(&world, &listeners, |l| scanner.probe(l)));
            (Some(scanner), servers)
        })
        .await
        .unwrap_or_else(|panicked| (None, Err(anyhow!("the scan panicked: {panicked}"))));
        scanner = scanned.0;
        let wait = match scanned.1 {
            Ok(servers) => {
                if retry > MIN_RETRY {
                    tracing::info!("dev servers are discovered again");
                }
                retry = MIN_RETRY;
                mirror.set_dev_servers(servers);
                interval
            }
            Err(error) => {
                // Once per streak: it repeats on every retry.
                if retry == MIN_RETRY {
                    tracing::warn!("dev servers can't be discovered, retrying: {error:#}");
                }
                mirror.set_dev_servers(Vec::new());
                let wait = retry;
                retry = (retry * 2).min(MAX_RETRY);
                wait
            }
        };
        tokio::select! {
            changed = store.changed() => if changed.is_err() { return },
            () = mirror.places_changed() => {}
            () = sleep(wait) => {}
        }
        sleep_until(started + MIN_GAP).await;
    }
}

/// How often to scan for what is shared now; `None` while no project is shared.
fn cadence(state: &State) -> Option<Duration> {
    let friends = state
        .friends
        .keys()
        .filter_map(|id| grant::effective(state, *id))
        .filter_map(|grant| {
            if grant.grants().any(|project| project.shares_dev_servers()) {
                Some(OFFER_INTERVAL)
            } else {
                grant.grants().next().map(|_| HINT_INTERVAL)
            }
        });
    // A live session's sheet shows its dev servers, whoever its members are.
    let sessions = state
        .sessions
        .values()
        .filter(|session| session.is_live() && session.share.shares_projects())
        .map(|_| HINT_INTERVAL);
    friends.chain(sessions).min()
}

/// The process table and what probes found, kept between scans.
struct Scanner {
    system: System,
    own: Pid,
    t3: T3Local,
    /// By socket: the answer, and when it was given.
    probes: HashMap<Socket, (Probe, Instant)>,
}

impl Scanner {
    fn new(t3: T3Local) -> anyhow::Result<Self> {
        Ok(Self {
            system: System::new().context("reading processes")?,
            own: Pid::from_u32(std::process::id()),
            t3,
            probes: HashMap::new(),
        })
    }

    /// The TCP listeners a tunnel could reach, each with what tells whether it may be a dev
    /// server. This app's own listeners come without working directories.
    fn scan(&mut self) -> anyhow::Result<Vec<Listener>> {
        let sockets =
            listeners::get_all().map_err(|error| anyhow!("listing listening sockets: {error}"))?;
        let sockets: Vec<_> = sockets
            .into_iter()
            .filter(|socket| {
                socket.protocol == listeners::Protocol::TCP
                    && socket.state == listeners::SocketState::Listen
            })
            .collect();
        // T3 Code's server is whoever listens on its port; without it no session can be told.
        let t3_port = self.t3.port();
        let t3_server: HashSet<Pid> = sockets
            .iter()
            .filter(|socket| Some(socket.socket.port()) == t3_port)
            .map(|socket| Pid::from_u32(socket.process.pid))
            .collect();
        let sockets: Vec<_> = sockets
            .into_iter()
            .filter(|socket| reachable(socket.socket))
            .collect();
        // Names, parents and start times of every process; working directories and command
        // lines only of those that count.
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let lineages: HashMap<u32, Vec<Pid>> = sockets
            .iter()
            .map(|socket| socket.process.pid)
            .map(|pid| (pid, self.lineage(Pid::from_u32(pid))))
            .collect();
        let pids: Vec<Pid> = lineages.values().flatten().copied().collect();
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing()
                .with_cwd(UpdateKind::Always)
                .with_cmd(UpdateKind::Always),
        );
        let listeners: Vec<Listener> = sockets
            .into_iter()
            .map(|socket| {
                let pid = Pid::from_u32(socket.process.pid);
                let lineage = &lineages[&socket.process.pid];
                let process = self.system.process(pid);
                Listener {
                    socket: Socket {
                        addr: socket.socket,
                        pid: socket.process.pid,
                        started: process.map_or(0, |p| p.start_time()),
                    },
                    process: label(socket.process.name),
                    command: process
                        .map(|p| {
                            p.cmd()
                                .iter()
                                .map(|arg| arg.to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default(),
                    cwds: self.cwds(lineage),
                    t3_session: t3_session(&t3_server, pid, lineage),
                }
            })
            .collect();
        let seen: HashSet<Socket> = listeners.iter().map(|l| l.socket).collect();
        self.probes.retain(|socket, _| seen.contains(socket));
        Ok(listeners)
    }

    /// What `listener` answers, asked once per socket (again later if it told nothing).
    fn probe(&mut self, listener: &Listener) -> Probe {
        let now = Instant::now();
        match self.probes.get(&listener.socket) {
            Some((Probe::Unknown, at)) if now.duration_since(*at) < PROBE_RETRY => Probe::Unknown,
            Some((Probe::Unknown, _)) | None => {
                let found = probe(connect_addr(listener.socket.addr));
                self.probes.insert(listener.socket, (found, now));
                found
            }
            Some((found, _)) => *found,
        }
    }

    /// `pid` and its nearest ancestors, up to [`MAX_ANCESTORS`]. A parent that started after
    /// its child holds a reused pid and ends the line. Empty for this app.
    fn lineage(&self, pid: Pid) -> Vec<Pid> {
        if pid == self.own {
            return Vec::new();
        }
        let mut lineage = vec![pid];
        let mut child = self.system.process(pid);
        while let Some(process) = child
            && lineage.len() <= MAX_ANCESTORS
        {
            child = process
                .parent()
                .and_then(|parent| self.system.process(parent))
                .filter(|parent| parent.start_time() <= process.start_time());
            if let Some(parent) = child {
                lineage.push(parent.pid());
            }
        }
        lineage
    }

    /// The working directories along `lineage` up to the first that can't be read.
    fn cwds(&self, lineage: &[Pid]) -> Vec<PathBuf> {
        lineage
            .iter()
            .map_while(|pid| Some(self.system.process(*pid)?.cwd()?.to_path_buf()))
            .collect()
    }
}

/// Whether the process holding a socket is T3 Code's server or one it started directly. T3
/// starts each provider's agent (and each terminal's shell) as its own child; what an agent's
/// shell then starts is a grandchild at least. Unknown counts as a session: without T3's
/// server, or with a process whose parent can't be told.
fn t3_session(t3_server: &HashSet<Pid>, pid: Pid, lineage: &[Pid]) -> bool {
    if t3_server.is_empty() || t3_server.contains(&pid) {
        return true;
    }
    match lineage.get(1) {
        Some(parent) => t3_server.contains(parent),
        // Only this app has no lineage; its listeners have no place anyway.
        None => !lineage.is_empty(),
    }
}

/// Asks the listener at `addr` what it is: a debugger answers `/json/version` with its
/// discovery JSON or echoes the JDWP handshake; any other answer is a service. Silence, or
/// a connection that fails, tells nothing.
fn probe(addr: SocketAddr) -> Probe {
    match ask(addr, HTTP_PROBE) {
        Some(answer) if !answer.is_empty() => {
            let answer = String::from_utf8_lossy(&answer).to_lowercase();
            if DEBUGGER_ANSWERS.iter().any(|word| answer.contains(word)) {
                Probe::Debugger
            } else {
                Probe::Service
            }
        }
        _ => match ask(addr, JDWP_HANDSHAKE) {
            Some(answer) if answer.starts_with(JDWP_HANDSHAKE) => Probe::Debugger,
            _ => Probe::Unknown,
        },
    }
}

/// Sends `request` and reads what comes back within [`PROBE_TIMEOUT`].
fn ask(addr: SocketAddr, request: &[u8]) -> Option<Vec<u8>> {
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROBE_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(PROBE_TIMEOUT)).ok()?;
    stream.write_all(request).ok()?;
    let mut answer = Vec::new();
    // A timeout ends the read with whatever arrived by then.
    let _ = stream.take(MAX_ANSWER).read_to_end(&mut answer);
    Some(answer)
}

/// Whether each socket still listens, held by the same process (pid and start time). Checked
/// as a tunnel opens: the port may have changed hands since the scan.
pub(super) fn still_held(sockets: &[Socket]) -> bool {
    let Ok(listening) = listeners::get_all() else {
        return false;
    };
    let Ok(mut system) = System::new() else {
        return false;
    };
    let pids: Vec<Pid> = sockets.iter().map(|s| Pid::from_u32(s.pid)).collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    !sockets.is_empty()
        && sockets.iter().all(|socket| {
            listening.iter().any(|l| {
                l.protocol == listeners::Protocol::TCP
                    && l.state == listeners::SocketState::Listen
                    && l.socket == socket.addr
                    && l.process.pid == socket.pid
            }) && system
                .process(Pid::from_u32(socket.pid))
                .is_some_and(|p| p.start_time() == socket.started)
        })
}

/// Where a tunnel to these sockets connects: each one's own address.
pub(super) fn target(sockets: &[Socket]) -> TunnelTarget {
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for addr in sockets.iter().map(|s| connect_addr(s.addr)) {
        if !addrs.contains(&addr) {
            addrs.push(addr);
        }
    }
    TunnelTarget(addrs)
}

/// The address to reach a listener on: its own, or loopback of its family for any address.
fn connect_addr(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, addr.port())
}

/// A listener a tunnel to `127.0.0.1` or `::1` reaches.
fn reachable(socket: SocketAddr) -> bool {
    let ip = socket.ip();
    socket.port() >= FIRST_UNPRIVILEGED && (ip.is_loopback() || ip.is_unspecified())
}

/// A process name as friends see it: `node`, not `node.exe`.
fn label(name: String) -> String {
    match name.strip_suffix(".exe") {
        Some(stem) if !stem.is_empty() => stem.to_owned(),
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Friend, ProjectAccess, ProjectShare, Session, Share, SharePolicy};
    use chrono::Utc;
    use iroh::SecretKey;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn scans_only_while_a_project_is_shared() {
        let project = Share {
            projects: [("p".to_owned(), ProjectShare::default())].into(),
            ..Share::default()
        };
        let everything = Share {
            all_projects: Some(ProjectAccess::default()),
            ..Share::default()
        };
        let dev_servers = |share: &Share| Share {
            share_dev_servers: true,
            ..share.clone()
        };
        let ports_only = Share {
            share_dev_servers: true,
            extra_ports: [9000].into(),
            ..Share::default()
        };
        let max = SecretKey::generate().public();
        let state = |forever: Share, paused: bool, sessions: Vec<(Share, bool)>| State {
            friends: [(
                max,
                Friend {
                    share: SharePolicy {
                        paused,
                        share: forever,
                    },
                    ..Friend::default()
                },
            )]
            .into(),
            sessions: sessions
                .into_iter()
                .enumerate()
                .map(|(i, (share, live))| {
                    let session = Session {
                        friends: [max].into(),
                        share,
                        live_since: live.then(Utc::now),
                        ..Session::default()
                    };
                    (i.to_string(), session)
                })
                .collect(),
            ..State::default()
        };
        assert_eq!(cadence(&State::default()), None);
        assert_eq!(cadence(&state(Share::default(), false, vec![])), None);
        assert_eq!(cadence(&state(ports_only, false, vec![])), None);
        assert_eq!(cadence(&state(dev_servers(&project), true, vec![])), None);
        assert_eq!(
            cadence(&state(project.clone(), false, vec![])),
            Some(HINT_INTERVAL)
        );
        assert_eq!(
            cadence(&state(dev_servers(&project), false, vec![])),
            Some(OFFER_INTERVAL)
        );
        assert_eq!(
            cadence(&state(dev_servers(&everything), false, vec![])),
            Some(OFFER_INTERVAL),
            "every project"
        );
        let session = |share: &Share, live| vec![(dev_servers(share), live)];
        assert_eq!(
            cadence(&state(Share::default(), false, session(&project, true))),
            Some(OFFER_INTERVAL),
            "only a live session shares"
        );
        assert_eq!(
            cadence(&state(Share::default(), false, session(&project, false))),
            None,
            "an ended session shares nothing"
        );
        assert_eq!(
            cadence(&state(Share::default(), true, session(&everything, true))),
            Some(HINT_INTERVAL),
            "its sheet shows them, though its one member is paused"
        );
    }

    fn scanner() -> Scanner {
        let dir = std::env::temp_dir();
        Scanner::new(T3Local::new(dir.clone(), dir)).unwrap()
    }

    #[test]
    fn own_listeners_come_without_working_directories() {
        let own = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = own.local_addr().unwrap().port();
        let found: Vec<_> = scanner()
            .scan()
            .unwrap()
            .into_iter()
            .filter(|l| l.socket.addr.port() == port)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].cwds.is_empty());
        assert_eq!(found[0].socket.pid, std::process::id());
        assert!(
            found[0].t3_session,
            "T3 Code isn't running: no session can be told"
        );
    }

    #[test]
    fn t3s_server_and_its_children_are_sessions_their_descendants_are_not() {
        let (server, agent, shell, dev) = (
            Pid::from_u32(10),
            Pid::from_u32(11),
            Pid::from_u32(12),
            Pid::from_u32(13),
        );
        let t3 = HashSet::from([server]);
        assert!(t3_session(&t3, server, &[server]));
        assert!(t3_session(&t3, agent, &[agent, server]));
        assert!(!t3_session(&t3, dev, &[dev, shell, agent, server]));
        assert!(!t3_session(&t3, dev, &[dev, Pid::from_u32(1)]));
        assert!(t3_session(&t3, dev, &[dev]), "parent unknown");
        assert!(
            t3_session(&HashSet::new(), dev, &[dev, shell]),
            "no T3 server"
        );
    }

    /// A loopback server answering each connection with `answer(request)`.
    fn serve(answer: fn(&[u8]) -> Option<Vec<u8>>) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut request = [0; 512];
                    let read = socket.read(&mut request).unwrap_or(0);
                    if let Some(reply) = answer(&request[..read]) {
                        let _ = socket.write_all(&reply);
                    } else {
                        thread::sleep(PROBE_TIMEOUT * 3);
                    }
                });
            }
        });
        addr
    }

    #[test]
    fn probes_tell_debuggers_from_services() {
        let vite = serve(|_| Some(b"HTTP/1.1 404 Not Found\r\n\r\n<!doctype html>".to_vec()));
        assert_eq!(probe(vite), Probe::Service);
        let inspector = serve(|_| {
            Some(
                b"HTTP/1.0 200 OK\r\n\r\n{\"Browser\": \"node.js/v22\", \"Protocol-Version\": \"1.1\"}"
                    .to_vec(),
            )
        });
        assert_eq!(probe(inspector), Probe::Debugger);
        let devtools = serve(|_| {
            Some(b"HTTP/1.1 200 OK\r\n\r\n{\"webSocketDebuggerUrl\": \"ws://x\"}".to_vec())
        });
        assert_eq!(probe(devtools), Probe::Debugger);
        let jdwp = serve(|request| (request == JDWP_HANDSHAKE).then(|| JDWP_HANDSHAKE.to_vec()));
        assert_eq!(probe(jdwp), Probe::Debugger);
        let silent = serve(|_| None);
        assert_eq!(probe(silent), Probe::Unknown);
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap();
        assert_eq!(probe(closed), Probe::Unknown, "nothing listens");
    }

    #[test]
    fn a_tunnel_reaches_sockets_only_while_the_same_process_holds_them() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut system = System::new().unwrap();
        let own = Pid::from_u32(std::process::id());
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[own]),
            true,
            ProcessRefreshKind::nothing(),
        );
        let started = system.process(own).unwrap().start_time();
        let held = Socket {
            addr,
            pid: std::process::id(),
            started,
        };
        assert!(still_held(&[held]));
        assert!(!still_held(&[Socket {
            started: started + 1,
            ..held
        }]));
        assert!(!still_held(&[Socket {
            pid: held.pid + 1,
            ..held
        }]));
        assert!(!still_held(&[]));
        drop(listener);
        assert!(!still_held(&[held]));
    }

    #[test]
    fn targets_are_the_sockets_own_addresses() {
        let at = |ip: &str, port| SocketAddr::new(ip.parse().unwrap(), port);
        let socket = |addr| Socket {
            addr,
            pid: 1,
            started: 1,
        };
        assert_eq!(
            target(&[socket(at("::1", 5173))]),
            TunnelTarget(vec![at("::1", 5173)])
        );
        assert_eq!(
            target(&[socket(at("0.0.0.0", 3000)), socket(at("::", 3000))]),
            TunnelTarget(vec![at("127.0.0.1", 3000), at("::1", 3000)])
        );
    }

    #[test]
    fn listeners_a_tunnel_cannot_reach_are_left_out() {
        let at = |ip: &str, port| SocketAddr::new(ip.parse().unwrap(), port);
        assert!(reachable(at("127.0.0.1", 5173)));
        assert!(reachable(at("::1", 5173)));
        assert!(reachable(at("0.0.0.0", 3000)));
        assert!(reachable(at("::", 3000)));
        assert!(!reachable(at("127.0.0.1", 80)), "privileged");
        assert!(!reachable(at("192.168.1.2", 5173)), "a LAN address only");
    }

    #[test]
    fn labels_drop_the_windows_extension() {
        assert_eq!(label("node.exe".into()), "node");
        assert_eq!(label("vite".into()), "vite");
        assert_eq!(label(".exe".into()), ".exe");
        assert_eq!(label("com.docker.backend".into()), "com.docker.backend");
    }
}
