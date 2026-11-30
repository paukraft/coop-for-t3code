//! This app's own MCP credential on its T3 Code. T3's `/mcp` takes only MCP OAuth
//! tokens, never the app's session, and no CLI command prints one, so the app signs in as a plain
//! MCP OAuth client without a click: a one-time pairing code from the CLI, then T3's own
//! register, decision (PKCE S256) and token endpoints on its loopback origin. It shows in T3
//! Code under Authorized clients as [`CLIENT_NAME`].
//!
//! Approved `full-access`: the friend's policy, not T3, is the limit, as for the app's session.
//! A plain client, not a peer link: it needs no Labs setting, and chats it starts carry no link
//! origin.
//!
//! The token lasts T3's 30 days with no refresh. It is kept private beside the session token,
//! obtained on the first agent call, and signed in for anew on the first call once it nears its
//! end ([`RENEW_BEFORE`]) or once T3 refuses it; the token it replaces is revoked.
//!
//! A host who revokes the client under Authorized clients sees it come back with the next agent
//! call, as the app's session comes back with the next friend request: what friends' agents may
//! do is set in Co-op (pause or change the share), and this credential is only how Co-op carries
//! that out. That re-creation is logged as a warning. Sign-ins run at most once per
//! [`ISSUE_INTERVAL`] (a clock of their own, the session's interval), so a refusal or a failing
//! CLI is not run in a loop; meanwhile calls fail with the last sign-in's reason.
//!
//! One sign-in at a time, on a task of its own holding the state: a caller that goes away (a
//! friend's call cut off) cannot stop it between steps, which would leave a pairing code unspent,
//! a token T3 issued unsaved or a replaced one unrevoked. Callers waiting meanwhile then find its
//! result. A sign-in that fails after the code was minted revokes the code.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail, ensure};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::secret::{digest, random_token};
use crate::store::write_private;
use crate::t3local::{ISSUE_INTERVAL, T3Local, plain_argument};

/// File name of the credential inside the data dir, beside the session token.
const CREDENTIAL_FILE: &str = "t3-mcp-credential.json";
/// The client's name, shown under T3 Code's Authorized clients; also the pairing code's label.
const CLIENT_NAME: &str = "Co-op for T3 Code (agents)";
/// The access approved: no narrower than anything a friend may be granted.
const ACCESS: &str = "full-access";
/// What a pairing code must carry to approve [`ACCESS`] (T3's `mcpClientScopes`), and no more:
/// until it is spent, the code could also buy an app session with these.
const PAIRING_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "source-control:write",
];
/// The code is spent within seconds; T3 drops it after this.
const PAIRING_TTL: &str = "2m";
/// T3 requires a loopback redirect, but nothing listens: the code comes back in the decision's
/// answer.
const REDIRECT_URI: &str = "http://127.0.0.1/coop-for-t3code";
/// A token this close to its end is replaced on its next use; one T3 issues for less than twice
/// this, at half its life.
const RENEW_BEFORE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// Each OAuth request on loopback; one that takes longer is a T3 that does not answer.
const OAUTH_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Credential {
    signer: Arc<Signer>,
    /// Held across read-or-sign-in (by the sign-in's own task while it runs), so overlapping
    /// callers share one sign-in.
    state: Arc<Mutex<State>>,
}

/// What signs in: T3 and where the token is kept.
struct Signer {
    t3: T3Local,
    file: PathBuf,
}

#[derive(Default)]
struct State {
    token: Option<Token>,
    signed_in_at: Option<Instant>,
    /// Why the last sign-in failed, told to callers until the next may run.
    failure: Option<String>,
}

/// What is kept: T3 knows the client from the token alone (revoking takes only the token, and
/// a client id is registered anew with each sign-in, as T3 derives it from the name).
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    access_token: String,
    /// Unix seconds.
    expires_at: u64,
    /// Unix seconds: from then on its next use signs in anew.
    renew_at: u64,
}

impl Credential {
    pub(super) fn new(t3: T3Local) -> Self {
        Self {
            signer: Arc::new(Signer {
                file: t3.data_file(CREDENTIAL_FILE),
                t3,
            }),
            state: Arc::default(),
        }
    }

    /// The token: the one held or saved while it has time left, else a new sign-in. One near
    /// its end is still used if signing in fails.
    pub(super) async fn token(&self) -> anyhow::Result<String> {
        let mut state = self.state.clone().lock_owned().await;
        if state.token.is_none() {
            state.token = self.signer.saved();
        }
        let now = unix_now();
        match state.token.clone() {
            Some(token) if now < token.renew_at => Ok(token.access_token),
            Some(token) if now < token.expires_at => {
                Ok(self.sign_in(state).await.unwrap_or_else(|error| {
                    tracing::debug!("renewing this app's MCP credential: {error:#}");
                    token.access_token
                }))
            }
            _ => self.sign_in(state).await,
        }
    }

    /// A new token after T3 refused `rejected`. Callers racing on the same rejected token share
    /// one sign-in, and a token saved meanwhile (by another instance of this app on the same
    /// data dir) is taken rather than replaced.
    pub(super) async fn renew(&self, rejected: &str) -> anyhow::Result<String> {
        let mut state = self.state.clone().lock_owned().await;
        let newer =
            |token: &Option<Token>| token.clone().filter(|token| token.access_token != rejected);
        if let Some(token) = newer(&state.token).or_else(|| newer(&self.signer.saved())) {
            state.token = Some(token.clone());
            return Ok(token.access_token);
        }
        tracing::warn!(
            "T3 Code refused this app's MCP credential (revoked under Authorized clients, or \
             expired); signing in again for friends' agents"
        );
        self.sign_in(state).await
    }

    /// Signs in on a task of its own, which holds `state` until it is done.
    async fn sign_in(&self, state: OwnedMutexGuard<State>) -> anyhow::Result<String> {
        tokio::spawn(self.signer.clone().sign_in(state))
            .await
            .map_err(|error| anyhow!("signing in to T3 Code's MCP failed: {error}"))?
    }
}

impl Signer {
    fn saved(&self) -> Option<Token> {
        serde_json::from_slice(&std::fs::read(&self.file).ok()?).ok()
    }

    async fn sign_in(self: Arc<Self>, mut state: OwnedMutexGuard<State>) -> anyhow::Result<String> {
        if let Some(wait) = state
            .signed_in_at
            .and_then(|at| ISSUE_INTERVAL.checked_sub(at.elapsed()))
        {
            let last = match &state.failure {
                Some(failure) => format!("the last one failed: {failure}"),
                None => "it signed in moments ago".to_owned(),
            };
            bail!(
                "not signing in to T3 Code's MCP again for {}s; {last}",
                wait.as_secs() + 1
            );
        }
        state.signed_in_at = Some(Instant::now());
        let fresh = match self.bootstrap().await {
            Ok(fresh) => fresh,
            Err(error) => {
                let error = error.context("signing in to T3 Code's MCP");
                state.failure = Some(format!("{error:#}"));
                return Err(error);
            }
        };
        state.failure = None;
        tracing::info!("signed in to T3 Code's MCP as {CLIENT_NAME:?}");
        // Unsaved it still serves until this app quits; T3 lists it either way.
        let saved = serde_json::to_vec(&fresh).expect("a token serializes");
        if let Err(error) = write_private(&self.file, &saved) {
            tracing::warn!("saving {}: {error}", self.file.display());
        }
        if let Some(replaced) = state.token.replace(fresh.clone()) {
            // Keeps Authorized clients at one entry; T3 has refused it anyway when it is gone.
            if let Err(error) = self.revoke(&replaced.access_token).await {
                tracing::debug!("revoking the replaced MCP credential: {error:#}");
            }
        }
        Ok(fresh.access_token)
    }

    async fn bootstrap(&self) -> anyhow::Result<Token> {
        let origin = self.t3.origin()?;
        let origin = origin.trim_end_matches('/');
        let pairing = self.pairing_code().await?;
        let signed_in = self.exchange_code(origin, &pairing.credential).await;
        if signed_in.is_err() {
            // Spent or not, the code must not outlive the sign-in it was for.
            if let Err(error) = self.revoke_code(&pairing.id).await {
                tracing::debug!("revoking the pairing code: {error:#}");
            }
        }
        signed_in
    }

    /// A one-time code from the CLI (`t3 auth pairing create`), which writes T3's database
    /// directly and works while the app runs.
    async fn pairing_code(&self) -> anyhow::Result<Pairing> {
        let mut args = vec!["auth", "pairing", "create", "--json", "--ttl", PAIRING_TTL];
        args.extend(["--label", CLIENT_NAME]);
        for scope in PAIRING_SCOPES {
            args.extend(["--scope", scope]);
        }
        let out = self
            .t3
            .run_cli(&args)
            .await
            .context("T3 Code refused a pairing code")?;
        serde_json::from_str(&out).context("reading the CLI's pairing code")
    }

    async fn revoke_code(&self, id: &str) -> anyhow::Result<()> {
        ensure!(plain_argument(id), "{id:?} is no pairing code id");
        self.t3
            .run_cli(&["auth", "pairing", "revoke", id])
            .await
            .map(drop)
    }

    /// Registers, approves with the pairing `code` and exchanges the authorization for a token.
    async fn exchange_code(&self, origin: &str, code: &str) -> anyhow::Result<Token> {
        let client_id = self.register(origin).await?;
        let verifier = random_token();
        let authorization = self.decide(origin, &client_id, code, &verifier).await?;
        self.exchange(origin, &client_id, &authorization, &verifier)
            .await
    }

    async fn register(&self, origin: &str) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Registered {
            client_id: String,
        }
        let registration = json!({"client_name": CLIENT_NAME, "redirect_uris": [REDIRECT_URI]});
        let request = self
            .post(format!("{origin}/oauth/mcp/register"))
            .json(&registration);
        let registered: Registered = answer(request, StatusCode::CREATED, "registering").await?;
        Ok(registered.client_id)
    }

    /// Approves the client with the pairing code; the authorization code T3 redirects with.
    async fn decide(
        &self,
        origin: &str,
        client_id: &str,
        code: &str,
        verifier: &str,
    ) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Decided {
            redirect_to: String,
        }
        let state = random_token();
        let decision = json!({
            "authorization": {
                "response_type": "code",
                "client_id": client_id,
                "redirect_uri": REDIRECT_URI,
                "code_challenge": digest(verifier),
                "code_challenge_method": "S256",
                "state": state,
                "resource": format!("{origin}/mcp"),
            },
            "decision": {"_tag": "pairing-code", "access": ACCESS, "code": code},
        });
        let request = self
            .post(format!("{origin}/oauth/mcp/decision"))
            .json(&decision);
        let decided: Decided = answer(request, StatusCode::OK, "approving").await?;
        let redirect = url::Url::parse(&decided.redirect_to).context("reading the approval")?;
        let query = |name: &str| {
            redirect
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        if let Some(error) = query("error_description").or_else(|| query("error")) {
            bail!("T3 Code did not approve: {error}");
        }
        ensure!(
            query("state").as_deref() == Some(state.as_str()),
            "T3 Code's approval is for another request"
        );
        query("code").ok_or_else(|| anyhow!("T3 Code's approval carries no code"))
    }

    async fn exchange(
        &self,
        origin: &str,
        client_id: &str,
        authorization: &str,
        verifier: &str,
    ) -> anyhow::Result<Token> {
        #[derive(Deserialize)]
        struct Issued {
            access_token: String,
            expires_in: u64,
        }
        let resource = format!("{origin}/mcp");
        let form = [
            ("grant_type", "authorization_code"),
            ("code", authorization),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", client_id),
            ("code_verifier", verifier),
            ("resource", &resource),
        ];
        let request = self.post(format!("{origin}/oauth/mcp/token")).form(&form);
        let issued: Issued = answer(request, StatusCode::OK, "exchanging the code").await?;
        ensure!(
            !issued.access_token.is_empty(),
            "T3 Code issued an empty token"
        );
        Ok(Token::new(issued.access_token, issued.expires_in))
    }

    /// RFC 7009: T3 answers 200 whether or not it knew the token.
    async fn revoke(&self, token: &str) -> anyhow::Result<()> {
        let origin = self.t3.origin()?;
        self.post(format!("{}/oauth/mcp/revoke", origin.trim_end_matches('/')))
            .form(&[("token", token)])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    fn post(&self, url: String) -> reqwest::RequestBuilder {
        self.t3.http().post(url).timeout(OAUTH_TIMEOUT)
    }
}

/// What `t3 auth pairing create --json` prints, as far as it is read.
#[derive(Deserialize)]
struct Pairing {
    id: String,
    credential: String,
}

impl Token {
    /// A token T3 issued now for `expires_in` seconds.
    fn new(access_token: String, expires_in: u64) -> Token {
        let expires_at = unix_now().saturating_add(expires_in);
        let margin = RENEW_BEFORE.as_secs().min(expires_in / 2);
        Token {
            access_token,
            expires_at,
            renew_at: expires_at - margin,
        }
    }
}

/// `request`'s JSON answer if T3 answered `expected`; otherwise an error with what T3 said.
async fn answer<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    expected: StatusCode,
    step: &str,
) -> anyhow::Result<T> {
    let response = request.send().await.with_context(|| step.to_owned())?;
    let status = response.status();
    if status != expected {
        let said: Value = response.json().await.unwrap_or_default();
        let said = ["error_description", "message", "error"]
            .into_iter()
            .find_map(|key| said[key].as_str().map(str::to_owned))
            .unwrap_or_default();
        bail!("{step}: T3 Code answered {status} {said}");
    }
    response
        .json()
        .await
        .with_context(|| format!("{step}: reading T3 Code's answer"))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_leaves_short_tokens_half_their_life() {
        let month = Token::new("t".into(), 30 * 24 * 60 * 60);
        assert_eq!(month.expires_at - month.renew_at, RENEW_BEFORE.as_secs());
        let hour = Token::new("t".into(), 3600);
        assert_eq!(hour.expires_at - hour.renew_at, 1800);
        let forever = Token::new("t".into(), u64::MAX);
        assert_eq!(forever.expires_at, u64::MAX);
    }
}
