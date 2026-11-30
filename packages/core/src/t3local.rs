//! The local T3 Code install: where its server answers, the long-lived session this app holds
//! on it, its CLI, and the deep link that pairs an environment into it. The session token never leaves this machine.
//!
//! The session's scopes cover every RPC the host proxy forwards (T3's `RPC_REQUIRED_SCOPES`):
//! orchestration, project and file reads, VCS and review reads, attachments and MCP apps take
//! `orchestration:*` or `filesystem:read`; terminals `terminal:*`; file writes a friend may be
//! granted `filesystem:write`, Git writes `source-control:write`. Nothing the proxy refuses or
//! answers itself (previews, settings, providers, access, relay, diagnostics) is in it.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::store::write_private;

/// File name of the cached session token inside the data dir.
pub const TOKEN_FILE: &str = "t3-session-token";
/// Scopes of this app's session: exactly what the host proxy may forward for a friend.
const SESSION_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "filesystem:read",
    "filesystem:write",
    "source-control:write",
    "terminal:read",
    "terminal:operate",
];
/// Where T3 Code says whether a session is valid: `200 {authenticated}`, never 401.
const SESSION_STATE: &str = "/api/auth/session";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_LABEL: &str = "Co-op for T3 Code";
/// The CLI issues this app's session (and its MCP credential) at most this often, whoever asks:
/// a user who revokes it in T3 Code is not overruled by the next friend request, and a CLI that
/// keeps failing is not run in a loop.
pub(crate) const ISSUE_INTERVAL: Duration = Duration::from_secs(60);
/// How long [`T3Local::status`] waits for the local server to accept a connection.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a CLI run may take: a link signs in over loopback in seconds, and a first run
/// migrates T3's database.
const CLI_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// T3's setting (`userdata/settings.json`) for Settings → Labs → Linked environments.
const LINKED_ENVIRONMENTS_SETTING: &str = "linkedEnvironmentsEnabled";

/// What T3 Code writes to `userdata/server-runtime.json` while its server runs.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub origin: String,
    pub server_version: Option<String>,
}

/// Whether this machine's T3 Code can be used right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum T3Status {
    /// Its server answers.
    Running {
        version: Option<String>,
    },
    /// Installed, but its server isn't up.
    NotRunning,
    NotInstalled,
}

#[derive(Debug, Clone)]
pub struct T3Local {
    home: PathBuf,
    origin: Option<String>,
    token_file: PathBuf,
    /// Held across read-or-issue so overlapping callers share one session.
    session: Arc<Mutex<Session>>,
    http: reqwest::Client,
}

/// What T3 Code says about a session.
#[derive(Debug, Deserialize)]
pub(crate) struct SessionState {
    pub authenticated: bool,
    /// Its exact scopes; absent on servers older than them.
    pub permissions: Option<Vec<String>>,
}

/// This app's session on T3 Code, and when the CLI was last asked for one.
#[derive(Debug, Default)]
struct Session {
    token: Option<String>,
    issued_at: Option<Instant>,
}

impl T3Local {
    /// T3 Code's data dir: `T3CODE_HOME`, else `~/.t3`, on every OS.
    pub fn default_home() -> Option<PathBuf> {
        std::env::var_os("T3CODE_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".t3")))
    }

    /// `home` is T3 Code's data dir, `token_file` where this app keeps its session (0600).
    pub fn new(home: PathBuf, token_file: PathBuf) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // The session must reach T3 Code and nothing else: no proxies, no redirects.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("a client without custom TLS roots always builds");
        Self {
            home,
            origin: None,
            token_file,
            session: Arc::default(),
            http,
        }
    }

    /// Talk to `origin` instead of the server in the runtime file (tests, mock servers).
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// The running server's runtime file; an error means T3 Code is not running.
    pub fn runtime(&self) -> anyhow::Result<Runtime> {
        let path = self.home.join("userdata").join("server-runtime.json");
        let bytes = fs::read(&path).map_err(|_| anyhow!("T3 Code is not running"))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    /// Where the T3 Code server answers, e.g. `http://127.0.0.1:3773`.
    pub fn origin(&self) -> anyhow::Result<String> {
        match &self.origin {
            Some(origin) => Ok(origin.clone()),
            None => Ok(self.runtime()?.origin),
        }
    }

    /// The local port the T3 Code server answers on, while it runs.
    pub fn port(&self) -> Option<u16> {
        url::Url::parse(&self.origin().ok()?)
            .ok()?
            .port_or_known_default()
    }

    pub fn server_version(&self) -> Option<String> {
        self.runtime().ok()?.server_version
    }

    /// Running when its server accepts connections: a runtime file outlives a crashed server.
    pub async fn status(&self) -> T3Status {
        let addrs = self
            .origin()
            .ok()
            .and_then(|origin| url::Url::parse(&origin).ok()?.socket_addrs(|| None).ok());
        if let Some(addrs) = addrs {
            let connect = TcpStream::connect(&*addrs);
            if matches!(timeout(PROBE_TIMEOUT, connect).await, Ok(Ok(_))) {
                return T3Status::Running {
                    version: self.server_version(),
                };
            }
        }
        if self.cli().is_some() {
            T3Status::NotRunning
        } else {
            T3Status::NotInstalled
        }
    }

    /// The `t3` launcher T3 Code Desktop installs into `<home>/bin`.
    pub fn cli(&self) -> Option<PathBuf> {
        let names: &[&str] = if cfg!(windows) {
            &["t3.cmd", "t3.exe"]
        } else {
            &["t3"]
        };
        let bin = self.home.join("bin");
        names
            .iter()
            .map(|name| bin.join(name))
            .find(|path| path.is_file())
    }

    /// The client every request to T3 Code's server goes through: it reaches that server and
    /// nothing else.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Where this app keeps the file `name` private beside its session token.
    pub(crate) fn data_file(&self, name: &str) -> PathBuf {
        self.token_file.with_file_name(name)
    }

    /// The session token: the saved one while T3 Code takes it with every scope this app asks
    /// for (one saved by an earlier version may lack one), else a new one through the CLI.
    pub async fn session_token(&self) -> anyhow::Result<String> {
        let mut session = self.session.lock().await;
        if let Some(token) = session.token.as_ref() {
            return Ok(token.clone());
        }
        let saved = fs::read_to_string(&self.token_file)
            .ok()
            .map(|saved| saved.trim().to_owned())
            .filter(|saved| !saved.is_empty());
        let fresh = match saved {
            Some(saved) if self.covers(&saved).await? => saved,
            Some(_) => {
                tracing::info!("the saved T3 Code session lacks scopes; issuing a new one");
                self.issue(&mut session).await?
            }
            None => self.issue(&mut session).await?,
        };
        session.token = Some(fresh.clone());
        Ok(fresh)
    }

    /// What T3 Code says about the session `token` stands for.
    pub(crate) async fn session_state(&self, token: &str) -> anyhow::Result<SessionState> {
        let url = format!("{}{SESSION_STATE}", self.origin()?.trim_end_matches('/'));
        let state = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .context("asking T3 Code about this app's session")?
            .json()
            .await
            .context("reading T3 Code's session state")?;
        Ok(state)
    }

    /// Whether T3 Code still takes `token`, with every scope in [`SESSION_SCOPES`].
    async fn covers(&self, token: &str) -> anyhow::Result<bool> {
        let state = self.session_state(token).await?;
        let scoped = state.permissions.is_none_or(|granted| {
            SESSION_SCOPES
                .iter()
                .all(|scope| granted.iter().any(|g| g == scope))
        });
        Ok(state.authenticated && scoped)
    }

    /// A new session after T3 Code turned `rejected` down (the user revoked it). Callers racing
    /// on the same rejected token share one new session; at most one is issued per
    /// [`ISSUE_INTERVAL`].
    pub async fn renew_session_token(&self, rejected: &str) -> anyhow::Result<String> {
        let mut session = self.session.lock().await;
        if let Some(current) = session
            .token
            .as_ref()
            .filter(|current| *current != rejected)
        {
            return Ok(current.clone());
        }
        let fresh = self.issue(&mut session).await?;
        session.token = Some(fresh.clone());
        Ok(fresh)
    }

    async fn issue(&self, session: &mut Session) -> anyhow::Result<String> {
        if let Some(wait) = session
            .issued_at
            .and_then(|at| ISSUE_INTERVAL.checked_sub(at.elapsed()))
        {
            bail!(
                "T3 Code refused this app's session; asking it for a new one in {}s",
                wait.as_secs() + 1
            );
        }
        session.issued_at = Some(Instant::now());
        let mut args = vec!["auth", "session", "issue", "--token-only", "--ttl", "3650d"];
        args.extend(["--label", SESSION_LABEL]);
        for scope in SESSION_SCOPES {
            args.extend(["--scope", scope]);
        }
        let token = self
            .run_cli(&args)
            .await
            .context("T3 Code refused a session")?;
        if token.is_empty() {
            bail!("T3 Code issued an empty session token");
        }
        write_private(&self.token_file, token.as_bytes())
            .with_context(|| format!("writing {}", self.token_file.display()))?;
        Ok(token)
    }

    /// Whether T3 Code's "Linked environments" (Settings → Labs) is on, which its server needs
    /// to link another environment; `None` if its settings cannot be read. Off unless set, as
    /// in T3 Code.
    pub fn linked_environments_enabled(&self) -> Option<bool> {
        let path = self.home.join("userdata").join("settings.json");
        let settings: serde_json::Value = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).ok()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
        };
        Some(settings[LINKED_ENVIRONMENTS_SETTING] == true)
    }

    /// Links the environment answering at `origin` into T3 Code's server, for its agents, with
    /// the environment's one-time `pairing_code`. Full access: the environment's own policy is
    /// the limit, as it is for the app. The code goes in on stdin (`--from -`, lines of `<url>
    /// <code>`), never on the command line, where any user of this computer could read it.
    /// That mode keeps a link T3 Code already holds for the environment and leaves the code
    /// unused, so a link to replace must be unlinked first.
    pub async fn link_environment(&self, origin: &str, pairing_code: &str) -> anyhow::Result<()> {
        let link = [
            "environment",
            "link",
            "--from",
            "-",
            "--access",
            "full-access",
        ];
        let input = format!("{origin} {pairing_code}\n");
        self.run(&link, Some(input.as_bytes()))
            .await
            .map(drop)
            .with_context(|| format!("T3 Code did not link {origin}"))
    }

    /// Forgets the linked environment `environment_id` in T3 Code's server; done also when it
    /// held no such link.
    pub async fn unlink_environment(&self, environment_id: &str) -> anyhow::Result<()> {
        if !plain_argument(environment_id) {
            bail!("{environment_id:?} is no environment id");
        }
        self.run_cli(&["environment", "unlink", environment_id])
            .await
            .map(drop)
            .with_context(|| format!("T3 Code did not unlink {environment_id}"))
    }

    /// Runs the CLI on this T3 home with `args`; its trimmed stdout, or an error carrying what
    /// it said.
    pub(crate) async fn run_cli(&self, args: &[&str]) -> anyhow::Result<String> {
        self.run(args, None).await
    }

    /// [`Self::run_cli`], with `input` on stdin. A run that takes longer than [`CLI_TIMEOUT`]
    /// (e.g. waiting on T3's database) is killed.
    async fn run(&self, args: &[&str], input: Option<&[u8]>) -> anyhow::Result<String> {
        let cli = self.cli().ok_or_else(|| {
            anyhow!(
                "T3 Code CLI not found in {}",
                self.home.join("bin").display()
            )
        })?;
        let running = format!("t3 {}", args[..2].join(" "));
        let mut child = command(&cli)
            .args(args)
            .arg("--base-dir")
            .arg(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A run whose caller is gone (a friend removed mid-link) is not left to finish.
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("running {running}"))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let out = async {
            if let Some(input) = input {
                stdin.write_all(input).await?;
            }
            // Closed, so a CLI reading stdin sees its end.
            drop(stdin);
            child.wait_with_output().await
        };
        let out = timeout(CLI_TIMEOUT, out)
            .await
            .map_err(|_| anyhow!("{running} did not finish within {CLI_TIMEOUT:?}"))?
            .with_context(|| format!("running {running}"))?;
        if !out.status.success() {
            let said = [&out.stderr, &out.stdout]
                .map(|output| String::from_utf8_lossy(output).trim().to_owned())
                .into_iter()
                .find(|said| !said.is_empty())
                .unwrap_or_else(|| out.status.to_string());
            bail!(said);
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

/// Whether `value` can only be read as a value on a command line: no option (`-…`), no spaces
/// or quotes.
pub(crate) fn plain_argument(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A command for `program` that opens no console window on Windows.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// Deep link that opens T3 Code's pairing dialog for an environment answering on
/// `http://localhost:<port>` with the one-time pairing `code`.
pub fn pair_link(port: u16, code: &str) -> String {
    let pairing_url = format!("http://localhost:{port}/pair#token={code}");
    let encoded: String = url::form_urlencoded::byte_serialize(pairing_url.as_bytes()).collect();
    format!("t3code://pair?pairingUrl={encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::http::HeaderMap;
    use axum::routing::get;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::path::Path;

    fn local(home: &Path) -> T3Local {
        T3Local::new(home.to_owned(), home.join("data").join(TOKEN_FILE))
    }

    /// A T3 Code server that knows `sessions` (token → its scopes) and nothing else.
    async fn server(sessions: &[(&str, &[&str])]) -> String {
        let sessions: Arc<HashMap<String, Vec<String>>> = Arc::new(
            sessions
                .iter()
                .map(|(token, scopes)| {
                    let scopes = scopes.iter().map(|s| (*s).to_owned()).collect();
                    (format!("Bearer {token}"), scopes)
                })
                .collect(),
        );
        let state = move |headers: HeaderMap| {
            let sessions = sessions.clone();
            async move {
                let presented = headers.get("authorization").and_then(|v| v.to_str().ok());
                let state: Value = match presented.and_then(|p| sessions.get(p)) {
                    Some(scopes) => json!({"authenticated": true, "permissions": scopes}),
                    None => json!({"authenticated": false}),
                };
                Json(state)
            }
        };
        let app = axum::Router::new().route(SESSION_STATE, get(state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        origin
    }

    /// A `t3` CLI that prints a new token each run (`token-1`, …) and records its arguments.
    #[cfg(unix)]
    fn fake_cli(home: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"$@\" > \"{args}\"\nn=$(cat \"{c}\" 2>/dev/null || echo 0)\nn=$((n+1))\necho $n > \"{c}\"\necho token-$n\n",
            args = home.join("args").display(),
            c = home.join("count").display(),
        );
        fs::write(bin.join("t3"), script).unwrap();
        fs::set_permissions(bin.join("t3"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn cli_runs(home: &Path) -> usize {
        fs::read_to_string(home.join("count")).map_or(0, |count| count.trim().parse().unwrap())
    }

    #[test]
    fn reads_the_runtime_file() {
        let home = tempfile::tempdir().unwrap();
        let t3 = local(home.path());
        assert!(t3.origin().is_err());
        fs::create_dir_all(home.path().join("userdata")).unwrap();
        fs::write(
            home.path().join("userdata/server-runtime.json"),
            r#"{"version":1,"pid":1,"origin":"http://127.0.0.1:3773","serverVersion":"0.1.13"}"#,
        )
        .unwrap();
        assert_eq!(t3.origin().unwrap(), "http://127.0.0.1:3773");
        assert_eq!(t3.server_version().as_deref(), Some("0.1.13"));
        let mocked = t3.with_origin("http://127.0.0.1:9");
        assert_eq!(mocked.origin().unwrap(), "http://127.0.0.1:9");
        assert_eq!(mocked.port(), Some(9));
    }

    #[tokio::test]
    async fn uses_a_saved_token_t3_takes_without_the_cli() {
        let home = tempfile::tempdir().unwrap();
        let origin = server(&[("saved", SESSION_SCOPES)]).await;
        let t3 = local(home.path()).with_origin(origin);
        assert!(t3.session_token().await.is_err(), "no CLI, no saved token");
        write_private(&home.path().join("data").join(TOKEN_FILE), b"saved\n").unwrap();
        assert_eq!(t3.session_token().await.unwrap(), "saved");

        // Unchecked while T3 Code does not answer: nothing to use yet, and nothing issued.
        let down = local(home.path()).with_origin("http://127.0.0.1:9");
        assert!(down.session_token().await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_saved_token_short_of_a_scope_or_revoked_is_replaced() {
        // What v1 of this app asked for, before friends could write files or use Git.
        let v1 = [
            "orchestration:read",
            "orchestration:operate",
            "filesystem:read",
            "terminal:read",
            "terminal:operate",
        ];
        for (saved, scopes) in [
            ("narrow", &["orchestration:read", "filesystem:read"][..]),
            ("v1", &v1[..]),
            ("revoked", &[][..]),
        ] {
            let home = tempfile::tempdir().unwrap();
            fake_cli(home.path());
            let known = [(saved, scopes)];
            let known: &[(&str, &[&str])] = if scopes.is_empty() { &[] } else { &known };
            let t3 = local(home.path()).with_origin(server(known).await);
            write_private(&home.path().join("data").join(TOKEN_FILE), saved.as_bytes()).unwrap();
            assert_eq!(t3.session_token().await.unwrap(), "token-1", "{saved}");
            assert_eq!(cli_runs(home.path()), 1);
        }
    }

    #[test]
    fn pair_link_is_encoded() {
        assert_eq!(
            pair_link(41234, "abc"),
            "t3code://pair?pairingUrl=http%3A%2F%2Flocalhost%3A41234%2Fpair%23token%3Dabc"
        );
    }

    /// A `t3` CLI that records its arguments and what it read on stdin.
    #[cfg(unix)]
    fn recording_cli(home: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"$@\" > \"{args}\"\ncat > \"{stdin}\"\n",
            args = home.join("args").display(),
            stdin = home.join("stdin").display(),
        );
        fs::write(bin.join("t3"), script).unwrap();
        fs::set_permissions(bin.join("t3"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pairing_code_goes_on_stdin_never_on_the_command_line() {
        let home = tempfile::tempdir().unwrap();
        recording_cli(home.path());
        let t3 = local(home.path());
        t3.link_environment("http://localhost:47800", "-secret-code")
            .await
            .unwrap();
        let args = fs::read_to_string(home.path().join("args")).unwrap();
        assert_eq!(
            args.trim(),
            format!(
                "environment link --from - --access full-access --base-dir {}",
                home.path().display()
            )
        );
        assert!(!args.contains("secret"));
        let stdin = fs::read_to_string(home.path().join("stdin")).unwrap();
        assert_eq!(stdin, "http://localhost:47800 -secret-code\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_plain_ids_are_unlinked() {
        let home = tempfile::tempdir().unwrap();
        recording_cli(home.path());
        let t3 = local(home.path());
        for id in ["--base-dir=/tmp/elsewhere", "-x", "a b", ""] {
            assert!(t3.unlink_environment(id).await.is_err(), "{id:?}");
        }
        assert!(!home.path().join("args").exists(), "the CLI never ran");
        t3.unlink_environment("coop-0123abcd").await.unwrap();
        let args = fs::read_to_string(home.path().join("args")).unwrap();
        assert!(args.starts_with("environment unlink coop-0123abcd --base-dir"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn issues_and_renews_through_the_cli() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        fake_cli(home.path());
        let origin = server(&[("token-1", SESSION_SCOPES)]).await;

        let t3 = local(home.path()).with_origin(origin.clone());
        assert_eq!(t3.session_token().await.unwrap(), "token-1");
        assert_eq!(t3.session_token().await.unwrap(), "token-1");
        let args = fs::read_to_string(home.path().join("args")).unwrap();
        assert!(args.starts_with("auth session issue --token-only --ttl 3650d"));
        for scope in SESSION_SCOPES {
            assert!(args.contains(&format!("--scope {scope}")), "{scope}");
        }
        for never in [
            "settings:write",
            "providers:manage",
            "access:write",
            "preview:operate",
        ] {
            assert!(!args.contains(never), "{never}");
        }

        let file = home.path().join("data").join(TOKEN_FILE);
        assert_eq!(fs::read_to_string(&file).unwrap(), "token-1");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // A later run starts from the saved token.
        let t3 = local(home.path()).with_origin(origin);
        assert_eq!(t3.session_token().await.unwrap(), "token-1");
        assert_eq!(t3.renew_session_token("token-1").await.unwrap(), "token-2");
        // A caller still holding the old token gets the renewed one, not a third.
        assert_eq!(t3.renew_session_token("token-1").await.unwrap(), "token-2");
        // Turned down again right away: the CLI is not run again so soon.
        assert!(t3.renew_session_token("token-2").await.is_err());
        assert_eq!(cli_runs(home.path()), 2);
    }
}
