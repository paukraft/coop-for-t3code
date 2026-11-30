//! How the host appears in a friend's T3 Code: a stable environment of its own per friend, so
//! the friend's client never learns (or collides with) the host's real environment id, and
//! offering only the features the proxy carries.

use crate::grant::{Cap, Grant, Preset};
use crate::shell::keep_keys;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// `ExecutionEnvironmentDescriptor` fields a friend's client gets: every required one, the
/// protocol version it checks, and the migration its shell cache is keyed by.
const DESCRIPTOR_KEYS: [&str; 7] = [
    "environmentId",
    "label",
    "platform",
    "serverVersion",
    "orchestrationProtocolVersion",
    "databaseMigration",
    "capabilities",
];

/// `ExecutionEnvironmentCapabilities` the proxy carries to every friend: wire shapes the client
/// must agree on, and features whose RPCs, commands and routes a friend may use (always subject
/// to their grant). Left out: whatever reaches blocked RPCs or commands (pull requests and
/// issues, project organization and creation, storage and diagnostics, settings and scripts,
/// updates, local server stop, the server browser, voice, schedules, peer links and MCP
/// approvals), the routes a link may use besides `/mcp` (`linkThreadStream`,
/// `linkClientPairing`, `linkPairingForLink`: the friend's T3 Code would read chats and ask for
/// credentials there), features a grant may add (see [`ORGANIZE_CAPABILITY_KEYS`]), the shell
/// omission flags (see `rpc::fields`), and anything T3 adds later until reviewed
/// here. Every capability but `repositoryIdentity` (which decodes to `false`) is optional, so
/// the result stays a valid descriptor.
const CAPABILITY_KEYS: [&str; 23] = [
    "repositoryIdentity",
    "connectionProbe",
    // The guest proxy renews a key-bound session at `/oauth/token`.
    "accessTokenRenewal",
    "attachmentUploads",
    "questionAttachments",
    "fileAttachments",
    "sideChats",
    "vcsBranchStatus",
    "inlineMessageContext",
    "requiredWorktreeBootstrap",
    "threadStop",
    "threadForceStop",
    "threadVisitedTracking",
    "environmentThemes",
    "providerWorkspaceSnapshotsOnDemand",
    "modelCatalogRefresh",
    "serverResolvedCommandContext",
    "commandOutputStreaming",
    "freshContext",
    "ignoredFileListing",
    "ignoredFileSearch",
    // A friend's T3 Code links to an environment for its agents' tool calls (`crate::mcp`) only
    // when it has both: each call's mode limit applies, and work started there stays there.
    "mcpModeLimitHeader",
    "linkFence",
];

/// Carried while some project lets the friend organize chats. T3 Code's web client offers
/// settling, pinning and snoozing to anyone who may operate; of these it reads only the
/// auto-settle opt-out, other clients may read more.
const ORGANIZE_CAPABILITY_KEYS: [&str; 7] = [
    "threadSettlement",
    "threadAutoSettlement",
    "threadAutoSettleOptOut",
    "threadSnooze",
    "threadPinning",
    "threadPinReorder",
    "threadActiveReorder",
];

/// Carried while some project takes the friend's replies: renaming a chat
/// (`thread.metadata.update` with `regenerateTitle`) needs no more.
const REPLY_CAPABILITY_KEYS: [&str; 1] = ["threadTitleRegeneration"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub environment_id: String,
    pub label: String,
}

impl Identity {
    /// `host_id` and `friend_id` are the peers' stable public identities (iroh endpoint ids).
    pub fn new(host_id: &[u8], friend_id: &[u8], label: impl Into<String>) -> Identity {
        let mut hash = Sha256::new();
        hash.update(b"coop-for-t3code/environment/v1");
        for part in [host_id, friend_id] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        let hex: String = hash.finalize()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Identity {
            environment_id: format!("coop-{hex}"),
            label: label.into(),
        }
    }

    /// Rewrites an `ExecutionEnvironmentDescriptor` (`/.well-known/t3/environment`, and the
    /// `environment` inside server config and lifecycle events) to this identity and what the
    /// proxy carries for `grant`. Features the host's server lacks stay absent.
    pub fn rewrite_descriptor(&self, descriptor: &mut Value, grant: &Grant) {
        let Some(d) = descriptor.as_object_mut() else {
            return;
        };
        keep_keys(d, &DESCRIPTOR_KEYS);
        d.insert(
            "environmentId".into(),
            Value::String(self.environment_id.clone()),
        );
        d.insert("label".into(), Value::String(self.label.clone()));
        if let Some(capabilities) = d.get_mut("capabilities") {
            match capabilities.as_object_mut() {
                Some(capabilities) => {
                    let organize = grant.allows_anywhere(Cap::Organize);
                    let replies = grant.grants().any(|p| p.most().preset >= Preset::Reply);
                    capabilities.retain(|key, _| {
                        let key = key.as_str();
                        CAPABILITY_KEYS.contains(&key)
                            || organize && ORGANIZE_CAPABILITY_KEYS.contains(&key)
                            || replies && REPLY_CAPABILITY_KEYS.contains(&key)
                    });
                }
                None => *capabilities = json!({}),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_id_is_stable_per_pair_and_unambiguous() {
        let a = Identity::new(b"host", b"friend", "Pau");
        assert_eq!(a, Identity::new(b"host", b"friend", "Pau"));
        assert_ne!(
            a.environment_id,
            Identity::new(b"host", b"other", "Pau").environment_id
        );
        assert_ne!(
            a.environment_id,
            Identity::new(b"friend", b"host", "Pau").environment_id
        );
        // Length prefixes keep ("ab","c") and ("a","bc") apart.
        assert_ne!(
            Identity::new(b"ab", b"c", "x").environment_id,
            Identity::new(b"a", b"bc", "x").environment_id
        );
        assert!(a.environment_id.starts_with("coop-") && a.environment_id.len() == 37);
    }

    /// T3 Code keeps a friend's environment by this id and refuses it under any other ("This
    /// address now runs a different T3 Code install"), with no way for Co-op to repair it: the
    /// derivation must never change, not even its prefix.
    #[test]
    fn environment_id_derivation_is_frozen() {
        assert_eq!(
            Identity::new(&[1; 32], &[2; 32], "").environment_id,
            "coop-6ca3dcf3c2764850ca51d6b422181c00"
        );
    }

    #[test]
    fn descriptor_gets_synthetic_id_label_and_carried_capabilities() {
        let identity = Identity::new(b"h", b"f", "Pau");
        let grant = Grant::default();
        let mut d = json!({
            "environmentId": "real-id", "label": "real-machine", "serverVersion": "1",
            "platform": {"os": "darwin", "arch": "arm64"}, "orchestrationProtocolVersion": 2,
            "databaseMigration": 40, "futureField": {"secret": 1},
            "capabilities": {
                "repositoryIdentity": true, "accessTokenRenewal": true, "attachmentUploads": true,
                "fileAttachments": {"maxUploadBytes": 52428800}, "threadStop": true,
                "shellThreadFamilies": true, "shellOlderSettled": true, "pullRequests": true,
                "issues": true, "serverBrowser": true, "peerLinks": true,
                "voiceTranscription": true, "threadSettlement": true, "localServerStop": true,
                "projectSettingsOverrides": true, "serverSelfUpdate": "respawn",
                "serverInstallation": {"kind": "npx"}, "futureCapability": true,
            },
        });
        identity.rewrite_descriptor(&mut d, &grant);
        assert_eq!(
            d,
            json!({
                "environmentId": identity.environment_id, "label": "Pau", "serverVersion": "1",
                "platform": {"os": "darwin", "arch": "arm64"}, "orchestrationProtocolVersion": 2,
                "databaseMigration": 40,
                "capabilities": {
                    "repositoryIdentity": true, "accessTokenRenewal": true,
                    "attachmentUploads": true, "fileAttachments": {"maxUploadBytes": 52428800},
                    "threadStop": true,
                },
            })
        );
        let mut odd = json!({"environmentId": "real-id", "capabilities": "all"});
        identity.rewrite_descriptor(&mut odd, &grant);
        assert_eq!(odd["capabilities"], json!({}));
    }

    #[test]
    fn agent_links_are_offered_without_the_routes_the_proxy_does_not_serve() {
        let identity = Identity::new(b"h", b"f", "Pau");
        let capabilities = json!({"mcpModeLimitHeader": true, "linkFence": true,
            "linkThreadStream": true, "linkClientPairing": true, "linkPairingForLink": true,
            "peerLinks": true});
        let mut d = json!({"environmentId": "real", "capabilities": capabilities});
        identity.rewrite_descriptor(&mut d, &Grant::default());
        assert_eq!(
            d["capabilities"],
            json!({"mcpModeLimitHeader": true, "linkFence": true})
        );
        // A host whose T3 Code cannot take agents' calls is not offered as able to.
        let mut old = json!({"environmentId": "real", "capabilities": {"threadStop": true}});
        identity.rewrite_descriptor(&mut old, &Grant::default());
        assert_eq!(old["capabilities"], json!({"threadStop": true}));
    }

    #[test]
    fn organize_and_reply_flags_follow_the_grant() {
        use crate::grant::test_support::{cap_all, grant_with, project, with_access};
        use crate::grant::{ChatScope, OrganizeAccess, ProjectAccess};
        let identity = Identity::new(b"h", b"f", "Pau");
        let host = json!({"environmentId": "real", "capabilities": {"threadSettlement": true,
            "threadSnooze": true, "threadPinning": true, "threadAutoSettleOptOut": true,
            "threadTitleRegeneration": true, "pullRequests": true, "localServerStop": true}});
        let flags = |grant: &Grant| {
            let mut d = host.clone();
            identity.rewrite_descriptor(&mut d, grant);
            let mut keys: Vec<_> = d["capabilities"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let read = grant_with([("p", project(Preset::ReadOnly, ChatScope::All))]);
        assert!(flags(&read).is_empty());
        let reply = grant_with([("p", project(Preset::ReplyAndNewChats, ChatScope::All))]);
        assert_eq!(flags(&reply), ["threadTitleRegeneration"]);
        let tidy = ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..ProjectAccess::default()
        };
        let mut organizing = grant_with([
            ("p", project(Preset::ReadOnly, ChatScope::All)),
            ("q", with_access(tidy, ChatScope::All)),
        ]);
        assert_eq!(
            flags(&organizing),
            [
                "threadAutoSettleOptOut",
                "threadPinning",
                "threadSettlement",
                "threadSnooze"
            ]
        );
        // Organizing does not bypass the agent: the approval cap keeps it.
        cap_all(&mut organizing);
        assert_eq!(flags(&organizing).len(), 4);
        organizing.paused = true;
        assert!(flags(&organizing).is_empty());
    }
}
