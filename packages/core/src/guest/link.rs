//! Linking the friend's environment into the local T3 Code server for its agents:
//! what the user would otherwise type as `t3 environment link`, done once the friend is in T3
//! Code (paired, so the app shows them), online, not hidden, and their coop serves agent calls.
//!
//! While the user hides the friend no link is made: the one rule hiding keeps here, the friend's
//! host holding to the rest. One T3 Code holds stays, as it does while the friend is offline or
//! pauses: it carries nothing then, since the friend's host refuses its calls, and works again
//! once they are shown. Only removal unlinks.
//!
//! The link's state is stored per friend ([`AgentLinkStatus`]) for the UI. A link the user
//! removes in T3 Code (its revoke reaches [`super::sign_in`]) is not made again until they ask
//! ([`relink`]); linking needs T3 Code's "Linked environments", which is the user's to turn on.
//!
//! The environment is linked under this pair's own id ([`super::environment_id`]), which the
//! guest proxy holds the friend's descriptor to: the friend never chooses what T3 Code links or
//! unlinks. The pairing code goes to the CLI on stdin, in the mode that keeps a link T3 Code
//! already holds; one it holds is unlinked first, since this node only links while it holds no
//! working token for it. A link is made when the CLI succeeds and its sign-in got the attempt's
//! token; otherwise the attempt fails with a reason the UI can show as it is.

use std::time::{Duration, Instant};

use iroh::EndpointId;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::auth::DESCRIPTOR;
use super::sign_in;
use crate::peers::PeerHandle;
use crate::store::{AgentLink, AgentLinkStatus, State, Store};
use crate::t3local::T3Local;

/// How often a friend's link is looked at without a change to wake it: T3 Code's setting may be
/// turned on at any time, and nothing tells.
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// The CLI tries a friend's link at most this often on its own: a link that keeps failing is not
/// retried in a loop, nor the friend's host asked for its descriptor on every change.
const RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// What T3 Code's server gives the descriptor on loopback.
const DESCRIPTOR_TIMEOUT: Duration = Duration::from_secs(3);
/// What a friend's descriptor carries when their coop serves agent calls (an older one strips
/// them); T3 Code links nothing without them (`PeerLinks.ts`).
const AGENT_CAPABILITIES: &[&str] = &["mcpModeLimitHeader", "linkFence"];

/// Keeps `peer`'s environment, `environment_id` here, linked for T3 Code's agents while the node
/// runs them.
pub(crate) async fn keep_linked(
    peer: PeerHandle,
    store: Store,
    t3: T3Local,
    environment_id: String,
) {
    let id = peer.id();
    let (mut online, mut stored) = (peer.state(), store.subscribe());
    let mut check = tokio::time::interval(CHECK_INTERVAL);
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(DESCRIPTOR_TIMEOUT)
        .build()
        .expect("a client without custom TLS roots always builds");
    let mut attempted: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = check.tick() => {}
            changed = online.changed() => if changed.is_err() { return },
            changed = stored.changed() => if changed.is_err() { return },
        }
        let reachable = online.borrow_and_update().remote.is_some();
        let Some(friend) = store.read(|state| Friend::of(state, &id)) else {
            return;
        };
        let since = attempted.map(|at| at.elapsed());
        let settled = match next(
            &friend,
            reachable,
            || t3.linked_environments_enabled(),
            since,
        ) {
            Next::Wait => continue,
            Next::Setting => settle(
                &store,
                &id,
                None,
                Err(AgentLinkStatus::NeedsLinkedEnvironments),
            ),
            Next::Link(port) => {
                attempted = Some(Instant::now());
                let attempt = Attempt {
                    store: &store,
                    t3: &t3,
                    friend: &id,
                    environment_id: &environment_id,
                    origin: format!("http://localhost:{port}"),
                };
                let (begun, outcome) = attempt.run(&http, friend.link.held).await;
                settle(&store, &id, begun.as_deref(), outcome)
            }
        };
        if let Err(error) = settled {
            tracing::warn!("saving {}'s agent link: {error:#}", id.fmt_short());
        }
    }
}

/// Makes the link again: the user asked, also after removing it in T3 Code. A link T3 Code
/// still holds is replaced.
pub(crate) fn relink(link: &mut AgentLink) {
    link.token = None;
    link.attempt = None;
    link.status = AgentLinkStatus::NotLinked;
}

/// The friends whose environment T3 Code may hold a link to.
pub(crate) fn held_links(state: &State) -> impl Iterator<Item = EndpointId> {
    let friends = state.friends.iter();
    friends.filter_map(|(id, friend)| friend.guest.agent_link.held.then_some(*id))
}

/// What linking a friend depends on in the store.
#[derive(Debug)]
struct Friend {
    link: AgentLink,
    /// T3 Code has them: it holds a client token.
    paired: bool,
    /// Where their environment answers, once it does.
    port: Option<u16>,
    /// The user hides them.
    hidden: bool,
}

impl Friend {
    fn of(state: &State, id: &EndpointId) -> Option<Self> {
        let guest = &state.friends.get(id)?.guest;
        Some(Self {
            link: guest.agent_link.clone(),
            paired: !guest.client_tokens.is_empty(),
            port: guest.port,
            hidden: guest.hidden,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    /// T3 Code's "Linked environments" is off.
    Setting,
    /// Link the environment answering on this port.
    Link(u16),
}

/// What `friend`'s link needs now. A link not tried yet, or waiting for the setting just turned
/// on, is tried at once; one that failed (or the friend's coop could not serve) once
/// [`RETRY_INTERVAL`] passed since this node last tried. `linking_enabled` reads T3 Code's
/// setting, only when it matters.
fn next(
    friend: &Friend,
    reachable: bool,
    linking_enabled: impl FnOnce() -> Option<bool>,
    since_attempt: Option<Duration>,
) -> Next {
    let settled = matches!(
        friend.link.status,
        AgentLinkStatus::Linked | AgentLinkStatus::RemovedByUser
    );
    let Some(port) = friend
        .port
        .filter(|_| friend.paired && reachable && !friend.hidden && !settled)
    else {
        return Next::Wait;
    };
    if linking_enabled() == Some(false) {
        return Next::Setting;
    }
    let fresh = matches!(
        friend.link.status,
        AgentLinkStatus::NotLinked | AgentLinkStatus::NeedsLinkedEnvironments
    );
    if fresh || since_attempt.is_none_or(|since| since >= RETRY_INTERVAL) {
        Next::Link(port)
    } else {
        Next::Wait
    }
}

/// The parts of T3's environment descriptor linking reads.
#[derive(Debug, Deserialize)]
struct Descriptor {
    #[serde(default)]
    capabilities: Map<String, Value>,
}

impl Descriptor {
    fn serves_agents(&self) -> bool {
        AGENT_CAPABILITIES
            .iter()
            .all(|capability| self.capabilities.get(*capability) == Some(&Value::Bool(true)))
    }
}

/// Why a link was not made, as the UI shows it.
const NOT_ANSWERING: &str = "Their environment did not answer.";
const NO_CLI: &str = "T3 Code's command line tool is missing. Open T3 Code once to install it.";
const NOT_REPLACED: &str = "T3 Code could not remove its earlier link to their environment.";
const NOT_LINKED: &str = "T3 Code could not link their environment.";
const KEPT_EARLIER: &str = "T3 Code kept an earlier link to their environment.";

fn failed(reason: &str) -> AgentLinkStatus {
    AgentLinkStatus::Failed {
        reason: reason.to_owned(),
    }
}

/// One try at linking the friend's environment, answering at `origin`.
struct Attempt<'a> {
    store: &'a Store,
    t3: &'a T3Local,
    friend: &'a EndpointId,
    environment_id: &'a str,
    origin: String,
}

impl Attempt<'_> {
    /// Links the environment as T3 Code will see it: its descriptor through this proxy, then
    /// the CLI, which signs in at [`super::sign_in`] with this attempt's code. `held`: T3 Code
    /// may hold a link to it already, which is unlinked first. The attempt begun (if it got
    /// that far), and whether the CLI linked; [`settle`] decides the rest.
    async fn run(
        &self,
        http: &reqwest::Client,
        held: bool,
    ) -> (Option<String>, Result<(), AgentLinkStatus>) {
        if let Err(status) = self.prepare(http, held).await {
            return (None, Err(status));
        }
        let begun = match sign_in::begin(self.store, self.friend) {
            Ok(begun) => begun,
            Err(error) => {
                tracing::warn!("starting a link attempt: {error:#}");
                return (None, Err(failed(NOT_LINKED)));
            }
        };
        let linked = self.t3.link_environment(&self.origin, &begun.code).await;
        let outcome = linked.map_err(|error| {
            if self.t3.linked_environments_enabled() == Some(false) {
                return AgentLinkStatus::NeedsLinkedEnvironments;
            }
            tracing::warn!("linking {} for agents: {error:#}", self.friend.fmt_short());
            failed(NOT_LINKED)
        });
        (Some(begun.attempt), outcome)
    }

    /// Whether the environment can be linked now: it serves agents, and T3 Code holds no link
    /// to it any more.
    async fn prepare(&self, http: &reqwest::Client, held: bool) -> Result<(), AgentLinkStatus> {
        if self.t3.cli().is_none() {
            return Err(failed(NO_CLI));
        }
        let descriptor = async {
            let url = format!("{}{DESCRIPTOR}", self.origin);
            let response = http.get(url).send().await?;
            response.error_for_status()?.json::<Descriptor>().await
        };
        let descriptor = descriptor.await.map_err(|error| {
            let friend = self.friend.fmt_short();
            tracing::info!("{friend}'s environment did not describe itself: {error}");
            failed(NOT_ANSWERING)
        })?;
        if !descriptor.serves_agents() {
            return Err(AgentLinkStatus::Unsupported);
        }
        if held && let Err(error) = self.t3.unlink_environment(self.environment_id).await {
            tracing::warn!("{error:#}");
            return Err(failed(NOT_REPLACED));
        }
        Ok(())
    }
}

/// Stores how linking went, unless `attempt` (the one begun, if any) is no longer the one in
/// progress: the user asked to link again, or removed the link, meanwhile. The link is made
/// when the CLI succeeded and the attempt's sign-in got its token. A link not made holds no
/// credentials: no token, nor a code or authorization left to buy one.
fn settle(
    store: &Store,
    friend: &EndpointId,
    attempt: Option<&str>,
    outcome: Result<(), AgentLinkStatus>,
) -> anyhow::Result<()> {
    store.update(|state| {
        let Some(friend) = state.friends.get_mut(friend) else {
            return;
        };
        let link = &mut friend.guest.agent_link;
        if attempt.is_some_and(|attempt| link.attempt.as_deref() != Some(attempt)) {
            return;
        }
        let status = match outcome {
            Ok(()) if link.token.is_some() => AgentLinkStatus::Linked,
            Ok(()) => failed(KEPT_EARLIER),
            Err(status) => status,
        };
        if status != AgentLinkStatus::Linked {
            link.token = None;
        }
        link.attempt = None;
        link.pairing = None;
        link.status = status;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ClientToken;

    fn friend(status: AgentLinkStatus) -> Friend {
        Friend {
            link: AgentLink {
                status,
                ..AgentLink::default()
            },
            paired: true,
            port: Some(47800),
            hidden: false,
        }
    }

    const ON: fn() -> Option<bool> = || Some(true);

    #[test]
    fn links_a_paired_reachable_friend_once_t3_can() {
        let fresh = friend(AgentLinkStatus::NotLinked);
        assert_eq!(next(&fresh, true, ON, None), Next::Link(47800));
        assert_eq!(
            next(&fresh, true, || None, None),
            Next::Link(47800),
            "the CLI will tell"
        );
        assert_eq!(next(&fresh, true, || Some(false), None), Next::Setting);
        assert_eq!(next(&fresh, false, ON, None), Next::Wait, "offline");
        let unpaired = Friend {
            paired: false,
            ..friend(AgentLinkStatus::NotLinked)
        };
        assert_eq!(next(&unpaired, true, ON, None), Next::Wait);
        let unbound = Friend {
            port: None,
            ..friend(AgentLinkStatus::NotLinked)
        };
        assert_eq!(next(&unbound, true, ON, None), Next::Wait);
        let hidden = Friend {
            hidden: true,
            ..friend(AgentLinkStatus::NotLinked)
        };
        assert_eq!(next(&hidden, true, ON, None), Next::Wait);
    }

    #[test]
    fn a_made_or_removed_link_is_left_alone() {
        for status in [AgentLinkStatus::Linked, AgentLinkStatus::RemovedByUser] {
            let settled = friend(status.clone());
            let read = || -> Option<bool> { panic!("the setting is not read for {status:?}") };
            assert_eq!(next(&settled, true, read, None), Next::Wait);
        }
    }

    #[test]
    fn failures_wait_for_the_retry_interval_and_the_setting_does_not() {
        let just = Some(Duration::from_secs(5));
        let later = Some(RETRY_INTERVAL);
        for status in [
            AgentLinkStatus::Failed { reason: "x".into() },
            AgentLinkStatus::Unsupported,
        ] {
            let tried = friend(status);
            assert_eq!(next(&tried, true, ON, just), Next::Wait);
            assert_eq!(next(&tried, true, ON, later), Next::Link(47800));
            assert_eq!(
                next(&tried, true, ON, None),
                Next::Link(47800),
                "after a restart"
            );
        }
        let waiting = friend(AgentLinkStatus::NeedsLinkedEnvironments);
        assert_eq!(
            next(&waiting, true, ON, just),
            Next::Link(47800),
            "turned on"
        );
        assert_eq!(next(&waiting, true, || Some(false), just), Next::Setting);
    }

    #[test]
    fn agents_are_served_with_both_capabilities() {
        let descriptor = |capabilities: Value| {
            let json = serde_json::json!({"capabilities": capabilities});
            serde_json::from_value::<Descriptor>(json).unwrap()
        };
        let both = serde_json::json!({"mcpModeLimitHeader": true, "linkFence": true});
        assert!(descriptor(both).serves_agents());
        for older in [
            serde_json::json!({}),
            serde_json::json!({"mcpModeLimitHeader": true}),
            serde_json::json!({"mcpModeLimitHeader": true, "linkFence": "yes"}),
        ] {
            assert!(!descriptor(older.clone()).serves_agents(), "{older}");
        }
    }

    /// A store with one friend whose link is `link`.
    fn stored(link: AgentLink) -> (tempfile::TempDir, Store, EndpointId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let id = iroh::SecretKey::generate().public();
        store
            .update(|state| {
                let mut friend = crate::store::Friend::default();
                friend.guest.agent_link = link;
                state.friends.insert(id, friend);
            })
            .unwrap();
        (dir, store, id)
    }

    fn link_of(store: &Store, id: &EndpointId) -> AgentLink {
        store.read(|state| state.friends[id].guest.agent_link.clone())
    }

    #[test]
    fn a_link_is_made_only_with_the_attempts_token() {
        let attempt = |token: Option<ClientToken>| AgentLink {
            attempt: Some("a1".into()),
            token,
            ..AgentLink::default()
        };
        let (_dir, store, id) = stored(attempt(Some(ClientToken::default())));
        settle(&store, &id, Some("a1"), Ok(())).unwrap();
        let link = link_of(&store, &id);
        assert_eq!(link.status, AgentLinkStatus::Linked);
        assert!(link.token.is_some() && link.attempt.is_none());

        // The CLI succeeded, but kept a link it held: no token came.
        let (_dir, store, id) = stored(attempt(None));
        settle(&store, &id, Some("a1"), Ok(())).unwrap();
        assert_eq!(link_of(&store, &id).status, failed(KEPT_EARLIER));
    }

    #[test]
    fn a_link_not_made_keeps_no_credentials() {
        let (_dir, store, id) = stored(AgentLink {
            attempt: Some("a1".into()),
            token: Some(ClientToken::default()),
            ..AgentLink::default()
        });
        settle(&store, &id, Some("a1"), Err(failed(NOT_LINKED))).unwrap();
        let link = link_of(&store, &id);
        assert_eq!(link.token, None);
        assert_eq!(link.attempt, None, "its authorizations buy nothing now");
        assert_eq!(link.status, failed(NOT_LINKED));
    }

    #[test]
    fn an_attempt_overtaken_settles_nothing() {
        // The user asked to link again (or removed the link) while the attempt ran.
        let (_dir, store, id) = stored(AgentLink {
            attempt: Some("a2".into()),
            ..AgentLink::default()
        });
        settle(&store, &id, Some("a1"), Err(failed(NOT_LINKED))).unwrap();
        let link = link_of(&store, &id);
        assert_eq!(link.status, AgentLinkStatus::NotLinked);
        assert_eq!(link.attempt.as_deref(), Some("a2"));
    }
}
