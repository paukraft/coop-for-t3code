//! Which of the host's local ports a friend may tunnel to.
//!
//! The host's own scan ([`attribute`]) decides which ports belong to which project: a listener
//! counts as a project's dev server when its process (or a near ancestor) runs inside the
//! project's workspace root or one of its threads' worktrees. T3 Code's discovered servers only
//! enrich that: their thread counts when it belongs to the same project (and, in a worktree, is
//! one of the worktree's threads). T3 ties a server to a thread by process ancestry alone, which
//! over-attributes on macOS and Linux and misses agents' servers on Windows.
//!
//! A tunnel is raw TCP: whoever reaches a debugger or an agent's control port runs code on the
//! host. So a listener only counts when nothing says it is one: its process is no T3 Code
//! session (T3's server or a process it started directly: a provider's agent, a terminal's
//! shell), its command line opens no debugger, and answering it briefly showed an ordinary
//! service (see [`Probe`]). Every listener on a port must count and agree, or the port is no
//! dev server.
//!
//! A dev server is the friend's when its project is shared with them with dev servers on and
//! its port not excluded there, every thread it is tied to is visible to them, and the folders
//! it runs in are open to them as files (so not inside a project they aren't shared). One tied to no thread (started in the workspace root, and not named by T3) goes with
//! its project, whatever chats are selected.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;

use crate::ids::{ProjectId, ThreadId};
use crate::policy::Policy;
use crate::sandbox::Sandbox;
use crate::world::{LocalServer, World};
use serde::Serialize;

/// A port as the friend's app lists it (the control stream's port list).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvertisedPort {
    pub port: u16,
    pub project_id: Option<ProjectId>,
    pub project_title: Option<String>,
    pub thread_id: Option<ThreadId>,
    pub label: String,
}

/// A TCP socket listening on this machine's loopback or any address, as the host's scan found
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub socket: Socket,
    /// Its process's name.
    pub process: String,
    /// Its process's command line, as far as it could be read.
    pub command: Vec<String>,
    /// The working directories of its process and then of its ancestors, nearest first, as far
    /// as they could be read. Empty for a process that is never a dev server.
    pub cwds: Vec<PathBuf>,
    /// Its process is T3 Code's server or one the server started directly (a provider's agent
    /// session, a terminal's shell). Set when that can't be told either.
    pub t3_session: bool,
}

/// A listening socket and who holds it, to tell again when a tunnel opens that it still does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Socket {
    pub addr: SocketAddr,
    pub pid: u32,
    /// When its process started, as the OS counts it.
    pub started: u64,
}

/// What a listener showed when the scan briefly talked to it on its own address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// It answered, and not as a debugger.
    Service,
    /// A debugger or remote-control endpoint: a Node inspector, a browser's DevTools, JDWP.
    Debugger,
    /// No telling (no answer in time, or no way to ask): treated as a debugger.
    Unknown,
}

/// A port the host's scan ties to a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevServer {
    pub port: u16,
    pub project_id: ProjectId,
    /// The threads whose worktree it runs in; empty when it runs in the workspace root.
    pub worktree_of: Vec<ThreadId>,
    /// The folder (canonical) each listener on the port was placed by: the friend may reach it
    /// only where they may reach every one of these as files.
    pub dirs: Vec<PathBuf>,
    /// Its process's name.
    pub label: String,
    /// Every socket listening on the port: a tunnel connects to these and no other.
    pub sockets: Vec<Socket>,
}

/// Where a tunnel to a port may connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelTarget {
    /// A dev server: the sockets the scan found, still held by the same processes.
    Scanned(Vec<Socket>),
    /// A port the host shares by hand, whatever answers there.
    Any,
}

/// Command-line switches that open a debugger or remote-control port. Their port answers raw
/// TCP with code execution; the probe catches most, these catch the process whatever port it
/// listens on.
const DEBUGGER_SWITCHES: [&str; 4] = [
    "--inspect",
    "--remote-debugging-",
    "--debug-port",
    "--debugger-port",
];
/// Words in a command line that name a debug server (`python -m debugpy`, `dlv`).
const DEBUGGER_WORDS: [&str; 3] = ["debugpy", "pydevd", "dlv"];

/// Whether a command line opens a debugger or remote-control port.
fn opens_debugger(command: &[String]) -> bool {
    command.iter().any(|arg| {
        let arg = arg.to_lowercase();
        DEBUGGER_SWITCHES.iter().any(|switch| arg.starts_with(switch))
            // Java's debug wire protocol: `-agentlib:jdwp=…`, `-Xrunjdwp:…`.
            || arg.contains("jdwp")
            || arg
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| DEBUGGER_WORDS.contains(&word))
    })
}

/// The dev servers among `listeners`, by the projects and worktrees in `world`. `probe` talks
/// to a listener that would otherwise count; it is asked of no other. A port counts only when
/// every listener on it (IPv4 and IPv6 may differ) counts and ties to the same place.
pub fn attribute(
    world: &World,
    listeners: &[Listener],
    mut probe: impl FnMut(&Listener) -> Probe,
) -> Vec<DevServer> {
    let places = Sandbox::of_world(world, |_| true, |_| true);
    let mut canonical: HashMap<&PathBuf, Option<PathBuf>> = HashMap::new();
    let mut ports: BTreeMap<u16, Option<DevServer>> = BTreeMap::new();
    for listener in listeners {
        let port = listener.socket.addr.port();
        // A port some listener already spoiled needs no more work.
        if matches!(ports.get(&port), Some(None)) {
            continue;
        }
        let mut place = || {
            // The nearest working directory inside any root. One that can't be resolved, or
            // whose roots are of several projects, ends the search: what lies beyond it is not
            // known, and a launcher elsewhere does not make it theirs.
            for cwd in &listener.cwds {
                let resolved = canonical
                    .entry(cwd)
                    .or_insert_with(|| dunce::canonicalize(cwd).ok())
                    .as_ref()?;
                if let Some(place) = places.place(resolved) {
                    return place.map(|place| (place, resolved.clone()));
                }
            }
            None
        };
        let server = place()
            .filter(|_| !listener.t3_session && !opens_debugger(&listener.command))
            .filter(|_| probe(listener) == Probe::Service)
            .map(|((project_id, worktree_of), dir)| DevServer {
                port,
                project_id,
                worktree_of,
                dirs: vec![dir],
                label: listener.process.clone(),
                sockets: vec![listener.socket],
            });
        match ports.get_mut(&port) {
            None => {
                ports.insert(port, server);
            }
            Some(seen) => match (seen.as_mut(), server) {
                (Some(a), Some(b))
                    if a.project_id == b.project_id && a.worktree_of == b.worktree_of =>
                {
                    a.dirs.extend(b.dirs);
                    a.sockets.extend(b.sockets);
                }
                _ => *seen = None,
            },
        }
    }
    ports.into_values().flatten().collect()
}

impl Policy<'_> {
    /// A server T3 Code discovered is shown to the friend when they may tunnel to its port.
    pub fn server_shared(&self, server: &LocalServer) -> bool {
        self.tunnel_target(server.port).is_some()
    }

    /// Where the friend's tunnel to `port` may connect right now, if anywhere.
    pub fn tunnel_target(&self, port: u16) -> Option<TunnelTarget> {
        if self.grant.paused {
            return None;
        }
        if self.grant.shared_ports.contains(&port) {
            return Some(TunnelTarget::Any);
        }
        self.world
            .dev_servers()
            .iter()
            .find(|server| server.port == port && self.dev_server(server).is_some())
            .map(|server| TunnelTarget::Scanned(server.sockets.clone()))
    }

    pub fn advertised_ports(&self) -> Vec<AdvertisedPort> {
        if self.grant.paused {
            return Vec::new();
        }
        let mut ports: Vec<AdvertisedPort> = self
            .world
            .dev_servers()
            .iter()
            .filter_map(|server| self.dev_server(server))
            .collect();
        for &port in &self.grant.shared_ports {
            if !ports.iter().any(|p| p.port == port) {
                ports.push(AdvertisedPort {
                    port,
                    project_id: None,
                    project_title: None,
                    thread_id: None,
                    label: "Shared port".to_owned(),
                });
            }
        }
        ports.sort_by_key(|p| p.port);
        ports
    }

    /// `server` as the friend sees it, if it is theirs (see the module docs).
    fn dev_server(&self, server: &DevServer) -> Option<AdvertisedPort> {
        let (project, _) = self.project(server.project_id.as_str())?;
        // The files' own rule: a worktree below an unshared project's root stays closed.
        if !server.dirs.iter().all(|dir| self.sandbox().holds(dir)) {
            return None;
        }
        let reported = self
            .world
            .local_servers()
            .iter()
            .find(|s| s.port == server.port && self.agrees(s, server));
        let reported_thread = reported.and_then(|s| s.thread_id.as_ref());
        let threads: Vec<&ThreadId> = server.worktree_of.iter().chain(reported_thread).collect();
        if !threads.iter().all(|t| self.thread(t.as_str()).is_some()) {
            return None;
        }
        let lineages: Vec<Vec<&str>> = threads.iter().map(|t| self.lineage(t.as_str())).collect();
        if !self
            .grant
            .serves(server.project_id.as_str(), server.port, &lineages)
        {
            return None;
        }
        Some(AdvertisedPort {
            port: server.port,
            project_id: Some(project.id.clone()),
            project_title: Some(project.title.clone()),
            thread_id: reported_thread
                .cloned()
                .or(match server.worktree_of.as_slice() {
                    [thread] => Some(thread.clone()),
                    _ => None,
                }),
            label: reported
                .and_then(|s| s.label.clone())
                .unwrap_or_else(|| server.label.clone()),
        })
    }

    /// Whether T3's thread for a server is one of the scan's: of the same project and, in a
    /// worktree, one of its threads.
    fn agrees(&self, reported: &LocalServer, server: &DevServer) -> bool {
        reported.thread_id.as_ref().is_some_and(|thread| {
            self.world
                .thread(thread.as_str())
                .is_some_and(|t| t.project_id == server.project_id)
                && (server.worktree_of.is_empty() || server.worktree_of.contains(thread))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::{grant_with, project, selected, share_dev_servers};
    use crate::grant::{ChatScope, Grant, Preset};
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::fs;
    use std::net::Ipv6Addr;

    /// Each advertised port with the thread it names.
    fn ports(policy: &Policy) -> Vec<(u16, Option<String>)> {
        policy
            .advertised_ports()
            .into_iter()
            .map(|p| (p.port, p.thread_id.map(|t| t.0)))
            .collect()
    }

    fn thread(id: &str) -> Option<String> {
        Some(id.to_owned())
    }

    #[test]
    fn dev_servers_of_shared_projects_are_tunnelable_when_sharing_is_on() {
        let mut grant = fixtures::grant();
        let host = fixtures::Host::new();
        let world = host.world;
        assert_eq!(
            Policy::new(&grant, &world).tunnel_target(5173),
            None,
            "dev-server sharing off"
        );
        share_dev_servers(&mut grant);
        let policy = Policy::new(&grant, &world);
        assert_eq!(
            policy.tunnel_target(5173),
            Some(TunnelTarget::Scanned(vec![fixtures::socket(5173)]))
        );
        assert!(
            policy.tunnel_target(4000).is_some(),
            "in the root, named by no thread"
        );
        assert_eq!(policy.tunnel_target(3000), None, "in a project not shared");
        assert_eq!(
            policy.tunnel_target(8080),
            None,
            "the scan ties it to no project"
        );
        assert_eq!(policy.tunnel_target(22), None, "not a dev server");
        assert_eq!(
            policy.advertised_ports(),
            vec![
                AdvertisedPort {
                    port: 4000,
                    project_id: Some(ProjectId::new("p-shared")),
                    project_title: Some("Title of p-shared".into()),
                    thread_id: None,
                    label: "node".into(),
                },
                AdvertisedPort {
                    port: 5173,
                    project_id: Some(ProjectId::new("p-shared")),
                    project_title: Some("Title of p-shared".into()),
                    thread_id: Some(ThreadId::new("t-shared")),
                    label: "vite".into(),
                },
            ]
        );
    }

    #[test]
    fn the_host_can_withhold_one_dev_server() {
        let mut grant = fixtures::grant();
        let shared = grant.projects.get_mut("p-shared").unwrap();
        *shared = shared.clone().with_dev_servers(BTreeSet::from([5173]));
        let host = fixtures::Host::new();
        let world = host.world;
        let policy = Policy::new(&grant, &world);
        assert_eq!(policy.tunnel_target(5173), None);
        assert_eq!(ports(&policy), vec![(4000, None)]);
    }

    #[test]
    fn a_dev_server_withheld_by_one_source_is_shared_only_by_another_showing_its_chat() {
        // Forever share: every chat, withholding :5173 (T3 ties it to `t-shared`).
        let forever = grant_with([(
            "p-shared",
            project(Preset::Reply, ChatScope::All).with_dev_servers(BTreeSet::from([5173])),
        )]);
        let session = |chat| {
            grant_with([(
                "p-shared",
                project(Preset::Reply, selected([chat])).with_dev_servers(BTreeSet::new()),
            )])
        };
        let host = fixtures::Host::new();
        let grant = forever.clone().join(session("t-other-chat"));
        let policy = Policy::new(&grant, &host.world);
        assert_eq!(
            policy.tunnel_target(5173),
            None,
            "the session hides `t-shared`"
        );
        assert_eq!(ports(&policy), vec![(4000, None)]);
        let grant = forever.join(session("t-shared"));
        let policy = Policy::new(&grant, &host.world);
        assert_eq!(
            ports(&policy),
            vec![(4000, None), (5173, thread("t-shared"))]
        );
    }

    #[test]
    fn dev_servers_of_projects_shared_through_everything_are_tunnelable() {
        let everything = |excluded: &[u16]| {
            project(Preset::ReadOnly, ChatScope::All)
                .with_dev_servers(excluded.iter().copied().collect())
        };
        let mut grant = Grant {
            all_projects: Some(everything(&[])),
            ..grant_with([("p-shared", project(Preset::Reply, ChatScope::All))])
        };
        let host = fixtures::Host::new();
        let world = host.world;
        let policy = Policy::new(&grant, &world);
        assert!(policy.tunnel_target(3000).is_some());
        assert!(
            policy.tunnel_target(5173).is_none(),
            "listed without dev servers"
        );
        grant.all_projects = Some(everything(&[3000]));
        assert!(Policy::new(&grant, &world).tunnel_target(3000).is_none());
    }

    #[test]
    fn manual_ports_are_shared_whatever_runs_there() {
        let mut grant = fixtures::grant();
        grant.shared_ports.insert(9000);
        grant.shared_ports.insert(3000);
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert_eq!(policy.tunnel_target(9000), Some(TunnelTarget::Any));
        assert_eq!(policy.tunnel_target(3000), Some(TunnelTarget::Any));
        // The hidden project behind :3000 is not named.
        assert_eq!(ports(&policy), vec![(3000, None), (9000, None)]);
    }

    #[test]
    fn selected_chats_drop_servers_of_hidden_chats_not_those_of_the_project() {
        let mut grant = grant_with([(
            "p-shared",
            project(Preset::Reply, selected(["t-other-chat"])),
        )]);
        share_dev_servers(&mut grant);
        let host = fixtures::Host::new();
        let world = host.world;
        let policy = Policy::new(&grant, &world);
        assert_eq!(
            policy.tunnel_target(5173),
            None,
            "T3 ties it to a hidden chat"
        );
        assert_eq!(ports(&policy), vec![(4000, None)]);
    }

    #[test]
    fn pause_closes_every_tunnel() {
        let mut grant = fixtures::grant();
        share_dev_servers(&mut grant);
        grant.shared_ports.insert(9000);
        grant.paused = true;
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        assert_eq!(policy.tunnel_target(5173), None);
        assert_eq!(policy.tunnel_target(9000), None);
        assert!(policy.advertised_ports().is_empty());
    }

    #[test]
    fn t3s_thread_counts_only_where_the_scan_agrees() {
        let host = fixtures::Host::new();
        let mut world = host.world;
        let worktree = |port, thread: &str| DevServer {
            port,
            project_id: ProjectId::new("p-shared"),
            worktree_of: vec![ThreadId::new(thread)],
            dirs: vec![host.root.join("shared")],
            label: "node".into(),
            sockets: vec![fixtures::socket(port)],
        };
        // T3 ties :5173 to `t-shared`; the scan finds it in `t-other-chat`'s worktree.
        world.set_dev_servers(vec![worktree(5173, "t-other-chat")]);
        let mut grant = grant_with([("p-shared", project(Preset::Reply, selected(["t-shared"])))]);
        share_dev_servers(&mut grant);
        assert_eq!(Policy::new(&grant, &world).tunnel_target(5173), None);
        grant = grant_with([(
            "p-shared",
            project(Preset::Reply, selected(["t-other-chat"])),
        )]);
        share_dev_servers(&mut grant);
        let policy = Policy::new(&grant, &world);
        assert_eq!(ports(&policy), vec![(5173, thread("t-other-chat"))]);
        assert_eq!(policy.advertised_ports()[0].label, "node", "not T3's");

        // T3 ties :3000 to `t-hidden` of `p-other`; the scan finds it in `p-shared`'s root.
        world.set_dev_servers(vec![DevServer {
            port: 3000,
            project_id: ProjectId::new("p-shared"),
            worktree_of: Vec::new(),
            dirs: vec![host.root.join("shared")],
            label: "node".into(),
            sockets: vec![fixtures::socket(3000)],
        }]);
        let policy = Policy::new(&grant, &world);
        assert_eq!(ports(&policy), vec![(3000, None)]);
    }

    #[test]
    fn a_worktree_shared_with_a_hidden_chat_stays_closed_whatever_t3_names() {
        let host = fixtures::Host::new();
        let mut world = host.world;
        // T3 ties :5173 to `t-shared`; the scan finds it in a worktree `t-other-chat` shares.
        world.set_dev_servers(vec![DevServer {
            port: 5173,
            project_id: ProjectId::new("p-shared"),
            worktree_of: vec![ThreadId::new("t-other-chat"), ThreadId::new("t-shared")],
            dirs: vec![host.root.join("shared")],
            label: "node".into(),
            sockets: vec![fixtures::socket(5173)],
        }]);
        let mut grant = grant_with([("p-shared", project(Preset::Reply, selected(["t-shared"])))]);
        share_dev_servers(&mut grant);
        assert_eq!(Policy::new(&grant, &world).tunnel_target(5173), None);
        grant = grant_with([("p-shared", project(Preset::Reply, ChatScope::All))]);
        share_dev_servers(&mut grant);
        let policy = Policy::new(&grant, &world);
        assert_eq!(ports(&policy), vec![(5173, thread("t-shared"))]);
    }

    #[test]
    fn debugger_command_lines_are_recognised() {
        let opens =
            |args: &[&str]| opens_debugger(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        for debugger in [
            &["node", "--inspect=127.0.0.1:0", "server.js"][..],
            &["node", "--inspect-brk", "x.js"],
            &["/Applications/Chrome", "--remote-debugging-port=9222"],
            &["chrome", "--remote-debugging-pipe"],
            &["java", "-agentlib:jdwp=transport=dt_socket,server=y", "App"],
            &["java", "-Xrunjdwp:transport=dt_socket"],
            &["python", "-m", "debugpy", "--listen", "5678", "app.py"],
            &["/usr/local/bin/dlv", "debug", "--headless"],
            &["electron", "--debug-port=1"],
        ] {
            assert!(opens(debugger), "{debugger:?}");
        }
        for plain in [
            &["node", "node_modules/.bin/vite"][..],
            &["next-server"],
            &["python", "-m", "http.server"],
            &["cargo", "run", "--bin", "inspector-ui"],
        ] {
            assert!(!opens(plain), "{plain:?}");
        }
    }

    /// `<tmp>/shared` is `p-shared`'s root with `t-shared`'s worktree at `<tmp>/shared/wt`,
    /// `<tmp>/other` is `p-other`'s, `<tmp>/away` belongs to no project.
    struct Disk {
        _dir: tempfile::TempDir,
        base: PathBuf,
        world: World,
    }

    impl Disk {
        fn new() -> Disk {
            let dir = tempfile::tempdir().unwrap();
            let base = dunce::canonicalize(dir.path()).unwrap();
            for d in ["shared/src", "shared/wt/src", "other", "away"] {
                fs::create_dir_all(base.join(d)).unwrap();
            }
            let p = |d: &str| base.join(d).to_str().unwrap().to_owned();
            let mut world = World::default();
            world
                .apply_shell_item(&fixtures::snapshot_item(fixtures::snapshot_with_roots(
                    &p("shared"),
                    &p("ro-missing"),
                    &p("other"),
                )))
                .unwrap();
            let mut thread = fixtures::thread_shell("t-shared", "p-shared", None);
            thread["worktreePath"] = json!(p("shared/wt"));
            world
                .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 11,
                    "location": "active", "thread": thread}))
                .unwrap();
            Disk {
                _dir: dir,
                base,
                world,
            }
        }

        fn listener(&self, port: u16, cwds: &[&str]) -> Listener {
            Listener {
                socket: fixtures::socket(port),
                process: "node".into(),
                command: vec!["node".into(), "server.js".into()],
                cwds: cwds.iter().map(|d| self.base.join(d)).collect(),
                t3_session: false,
            }
        }

        /// Each dev server among `listeners` with its project and worktree threads, every
        /// listener answering as a service.
        fn places(&self, listeners: &[Listener]) -> Vec<(u16, String, Vec<String>)> {
            attribute(&self.world, listeners, |_| Probe::Service)
                .into_iter()
                .map(|s| {
                    let threads = s.worktree_of.into_iter().map(|t| t.0).collect();
                    (s.port, s.project_id.0, threads)
                })
                .collect()
        }
    }

    #[test]
    fn listeners_belong_to_the_project_their_process_runs_in() {
        let disk = Disk::new();
        assert_eq!(
            disk.places(&[
                disk.listener(5000, &["shared"]),
                disk.listener(5001, &["shared/src"]),
                disk.listener(5002, &["shared/wt/src"]),
                disk.listener(5003, &["other"]),
                disk.listener(5004, &["away"]),
                disk.listener(5005, &[]),
            ]),
            vec![
                (5000, "p-shared".into(), vec![]),
                (5001, "p-shared".into(), vec![]),
                (5002, "p-shared".into(), vec!["t-shared".into()]),
                (5003, "p-other".into(), vec![]),
            ]
        );
    }

    #[test]
    fn the_nearest_ancestor_inside_a_project_decides() {
        let disk = Disk::new();
        assert_eq!(
            disk.places(&[
                // `npm run dev` in the project, its server moved elsewhere.
                disk.listener(5000, &["away", "away", "shared/src"]),
                disk.listener(5001, &["other", "shared"]),
                // An ancestor's directory that is gone hides what lies beyond it.
                disk.listener(5002, &["away", "gone", "shared"]),
            ]),
            vec![
                (5000, "p-shared".into(), vec![]),
                (5001, "p-other".into(), vec![])
            ]
        );
    }

    #[test]
    fn another_projects_worktree_inside_a_shared_project_keeps_its_chat() {
        let mut disk = Disk::new();
        fs::create_dir_all(disk.base.join("shared/hidden-wt")).unwrap();
        let mut thread = fixtures::thread_shell("t-hidden", "p-other", None);
        thread["worktreePath"] = json!(disk.base.join("shared/hidden-wt").to_str().unwrap());
        disk.world
            .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 12,
                "location": "active", "thread": thread}))
            .unwrap();
        let servers = attribute(
            &disk.world,
            &[disk.listener(5000, &["shared/hidden-wt"])],
            |_| Probe::Service,
        );
        assert_eq!(servers[0].project_id, ProjectId::new("p-other"));
        assert_eq!(servers[0].worktree_of, [ThreadId::new("t-hidden")]);
        disk.world.set_dev_servers(servers);
        let mut grant = fixtures::grant();
        share_dev_servers(&mut grant);
        assert_eq!(Policy::new(&grant, &disk.world).tunnel_target(5000), None);
        // Its chat shared but not its dev servers: the enclosing project's grant doesn't decide.
        grant.projects.insert(
            ProjectId::new("p-other"),
            project(Preset::ReadOnly, ChatScope::All),
        );
        assert_eq!(ports(&Policy::new(&grant, &disk.world)), vec![]);
    }

    #[test]
    fn a_shared_chats_worktree_at_an_unshared_projects_root_is_no_ones_place() {
        let mut disk = Disk::new();
        let mut thread = fixtures::thread_shell("t-in-other", "p-shared", None);
        thread["worktreePath"] = json!(disk.base.join("other").to_str().unwrap());
        disk.world
            .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 12,
                "location": "active", "thread": thread}))
            .unwrap();
        assert_eq!(disk.places(&[disk.listener(5000, &["other"])]), vec![]);
    }

    #[test]
    fn a_shared_chats_worktree_below_an_unshared_projects_root_stays_closed() {
        let mut disk = Disk::new();
        fs::create_dir_all(disk.base.join("other/wt")).unwrap();
        let mut chat = fixtures::thread_shell("t-in-other", "p-shared", None);
        chat["worktreePath"] = json!(disk.base.join("other/wt").to_str().unwrap());
        disk.world
            .apply_shell_item(&json!({"kind": "thread.updated", "sequence": 12,
                "location": "active", "thread": chat}))
            .unwrap();
        let servers = attribute(&disk.world, &[disk.listener(5000, &["other/wt"])], |_| {
            Probe::Service
        });
        assert_eq!(servers[0].project_id, ProjectId::new("p-shared"));
        disk.world.set_dev_servers(servers);
        let mut grant = fixtures::grant();
        share_dev_servers(&mut grant);
        let policy = Policy::new(&grant, &disk.world);
        assert_eq!(ports(&policy), vec![]);
        assert_eq!(policy.tunnel_target(5000), None);
        // With `p-other` shared too, its folder opens and so does the server.
        grant.projects.insert(
            ProjectId::new("p-other"),
            project(Preset::ReadOnly, ChatScope::All),
        );
        let policy = Policy::new(&grant, &disk.world);
        assert_eq!(ports(&policy), vec![(5000, thread("t-in-other"))]);
    }

    #[test]
    fn a_folder_of_several_projects_ends_the_search_for_a_place() {
        let mut disk = Disk::new();
        fs::create_dir_all(disk.base.join("twin")).unwrap();
        for (id, sequence) in [("p-twin-a", 12), ("p-twin-b", 13)] {
            let twin = fixtures::project_shell(id, disk.base.join("twin").to_str().unwrap());
            disk.world
                .apply_shell_item(
                    &json!({"kind": "project.updated", "sequence": sequence, "project": twin}),
                )
                .unwrap();
        }
        assert_eq!(
            disk.places(&[disk.listener(5000, &["twin", "shared"])]),
            vec![]
        );
    }

    #[test]
    fn a_port_counts_only_when_all_its_listeners_agree() {
        let disk = Disk::new();
        assert_eq!(
            disk.places(&[
                disk.listener(5000, &["shared"]),
                disk.listener(5000, &["shared/src"]),
                disk.listener(5001, &["shared"]),
                disk.listener(5001, &["away"]),
                disk.listener(5002, &["shared"]),
                disk.listener(5002, &["other"]),
                disk.listener(5003, &["shared"]),
                disk.listener(5003, &[]),
            ]),
            vec![(5000, "p-shared".into(), vec![])]
        );
    }

    #[test]
    fn a_port_keeps_every_socket_the_scan_found_on_it() {
        let disk = Disk::new();
        let mut v6 = disk.listener(5000, &["shared"]);
        v6.socket.addr = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 5000);
        let servers = attribute(
            &disk.world,
            &[disk.listener(5000, &["shared"]), v6.clone()],
            |_| Probe::Service,
        );
        assert_eq!(servers[0].sockets, vec![fixtures::socket(5000), v6.socket]);
    }

    #[test]
    fn debuggers_agents_and_unknown_listeners_are_never_dev_servers() {
        let disk = Disk::new();
        let mut inspector = disk.listener(5000, &["shared"]);
        inspector.command = vec!["node".into(), "--inspect=127.0.0.1:0".into()];
        let mut agent = disk.listener(5001, &["shared"]);
        agent.t3_session = true;
        let probed = disk.listener(5002, &["shared"]);
        let unknown = disk.listener(5003, &["shared"]);
        let service = disk.listener(5004, &["shared"]);
        // The debugger shares its port with a plain listener: the port goes too.
        let mut v6_debugger = disk.listener(5004, &["shared"]);
        v6_debugger.socket.addr = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 5004);
        v6_debugger.socket.pid = 2;
        let fine = disk.listener(5005, &["shared"]);
        let away = disk.listener(5006, &["away"]);
        let mut asked = Vec::new();
        let servers = attribute(
            &disk.world,
            &[
                inspector,
                agent,
                probed,
                unknown,
                service,
                v6_debugger,
                fine,
                away,
            ],
            |listener| {
                let socket = listener.socket;
                asked.push(socket.addr.port());
                match socket.addr.port() {
                    5002 => Probe::Debugger,
                    5003 => Probe::Unknown,
                    5004 if socket.pid == 2 => Probe::Debugger,
                    _ => Probe::Service,
                }
            },
        );
        assert_eq!(servers.iter().map(|s| s.port).collect::<Vec<_>>(), [5005]);
        assert_eq!(
            asked,
            [5002, 5003, 5004, 5004, 5005],
            "only candidates are probed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_resolved_before_placing() {
        use std::os::unix::fs::symlink;
        let disk = Disk::new();
        symlink(disk.base.join("away"), disk.base.join("shared/escape")).unwrap();
        symlink(disk.base.join("shared"), disk.base.join("away/into")).unwrap();
        assert_eq!(
            disk.places(&[
                disk.listener(5000, &["shared/escape"]),
                disk.listener(5001, &["away/into/src"]),
            ]),
            vec![(5001, "p-shared".into(), vec![])]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn case_variants_place_alike_on_case_insensitive_volumes() {
        let disk = Disk::new();
        if fs::metadata(disk.base.join("SHARED")).is_err() {
            return; // case-sensitive volume
        }
        assert_eq!(
            disk.places(&[disk.listener(5000, &["SHARED/SRC"])]),
            vec![(5000, "p-shared".into(), vec![])]
        );
    }
}
