//! Server config and lifecycle as a friend sees them: allowlists of what T3 Code's client reads
//! to chat in a remote environment, with the proxy's identity instead of the host's. Anything
//! T3 adds later stays behind until reviewed here.
//!
//! A friend who is held off ([`crate::Grant::paused`]) gets nothing of the host's server but
//! what keeps their client connected to an empty environment: the proxy's identity, the auth
//! descriptor, and neutral values where T3 requires one (no host paths, hostname, providers,
//! settings, keybindings or themes).

use crate::grant::Cap;
use crate::identity::Identity;
use crate::policy::Policy;
use crate::shell::keep_keys;
use serde_json::{Map, Value, json};

/// `ServerConfig` fields a friend's client gets: every required one, and the features that
/// shape how it reads threads and the shell. Left out: routes around the proxy
/// (`directEndpoints`), the host's machines (`remoteOpenTargets`), file manager reveals,
/// secret reference support, managed policy, project roots for new projects, diagnostics, usage
/// limits, and the shell omission features, which would have the client fetch rows through
/// reads the proxy refuses (see `rpc::fields`).
const CONFIG_KEYS: [&str; 19] = [
    "environment",
    "auth",
    "cwd",
    "hostname",
    "keybindingsConfigPath",
    "keybindings",
    "issues",
    "providers",
    "availableEditors",
    "observability",
    "settings",
    "shellResumeCompletionMarker",
    "threadLinkMetadata",
    "threadResumeCompletionMarker",
    "threadSnapshotPagination",
    "threadFind",
    "threadFindProgressive",
    "serverTime",
    "environmentThemes",
];

/// `ServerSettings` a friend's client reads to pick models and start runs, and the host's look.
/// Every settings field has a default, so the rest is simply absent. Left out among others:
/// credentials and secret providers, device hosts, source control, automation and scripts.
const SETTINGS_KEYS: [&str; 15] = [
    "favorites",
    "providerModelPreferences",
    "providerInstances",
    "defaultModelSelection",
    "fallbackModelSelection",
    "textGenerationModelSelection",
    "defaultRuntimeMode",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "projectSettingsOverrides",
    "promptSuggestionsEnabled",
    "defaultTheme",
    "defaultThemeSetAt",
    "defaultAppearance",
    "defaultAppearanceSetAt",
];

/// A shared project's overrides of the settings above.
const PROJECT_OVERRIDE_KEYS: [&str; 5] = [
    "defaultModelSelection",
    "defaultRuntimeMode",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "providerInstances",
];

/// `ProviderInstanceConfig` without its environment (variables and credentials).
const PROVIDER_INSTANCE_KEYS: [&str; 5] =
    ["driver", "displayName", "accentColor", "enabled", "config"];
/// What the client reads of a driver's own config: whether it is on, custom models, and the
/// registry agent it shows.
const PROVIDER_CONFIG_KEYS: [&str; 5] = [
    "enabled",
    "customModels",
    "source",
    "agentId",
    "registryIconUrl",
];

/// `ServerProvider` fields the model picker and composer read. Left out: install, update,
/// session import and usage details, and the host's runtime paths and per-workspace catalogs.
const PROVIDER_KEYS: [&str; 24] = [
    "instanceId",
    "driver",
    "displayName",
    "accentColor",
    "iconUrl",
    "badgeLabel",
    "continuation",
    "showInteractionModeToggle",
    "reportsContextWindow",
    "supportedRuntimeModes",
    "supportsConversationRollback",
    "supportsTextGeneration",
    "enabled",
    "installed",
    "version",
    "status",
    "auth",
    "checkedAt",
    "availability",
    "unavailableReason",
    "models",
    "updateRequiredModels",
    "slashCommands",
    "skills",
];
/// Of a provider's sign-in, only its state: never the host's account.
const PROVIDER_AUTH_KEYS: [&str; 1] = ["status"];

const EVENT_KEYS: [&str; 3] = ["version", "type", "payload"];
const LIFECYCLE_EVENT_KEYS: [&str; 4] = ["version", "sequence", "type", "payload"];

/// Stand in for a path and a name T3 requires (`TrimmedNonEmptyString`) where the host's stay
/// withheld.
const NO_PATH: &str = "/";
const NO_PROJECT: &str = "Nothing shared";

/// The config of a held-off friend's client: `config`'s environment, as the proxy's, and auth
/// descriptor; every other field T3 requires, empty or neutral.
fn held_off_config(policy: &Policy, identity: &Identity, config: &mut Value) {
    let mut held_off = json!({
        "cwd": NO_PATH,
        "keybindingsConfigPath": NO_PATH,
        "keybindings": [],
        "issues": [],
        "providers": [],
        "availableEditors": [],
        "observability": {
            "logsDirectoryPath": NO_PATH,
            "localTracingEnabled": false,
            "otlpTracesEnabled": false,
            "otlpMetricsEnabled": false,
            "otlpLogsEnabled": false,
        },
        // Every settings field decodes to its default.
        "settings": {},
    });
    for key in ["environment", "auth"] {
        if let Some(value) = config.get_mut(key) {
            held_off[key] = value.take();
        }
    }
    if let Some(environment) = held_off.get_mut("environment") {
        identity.rewrite_descriptor(environment, policy.grant);
    }
    *config = held_off;
}

pub(crate) fn sanitize_config(policy: &Policy, identity: &Identity, config: &mut Value) {
    if policy.grant.paused {
        return held_off_config(policy, identity, config);
    }
    let Some(obj) = config.as_object_mut() else {
        return;
    };
    keep_keys(obj, &CONFIG_KEYS);
    if let Some(environment) = obj.get_mut("environment") {
        identity.rewrite_descriptor(environment, policy.grant);
    }
    if let Some(settings) = obj.get_mut("settings") {
        sanitize_settings(policy, settings);
    }
    if let Some(providers) = obj.get_mut("providers") {
        sanitize_providers(providers);
    }
    // Editors open on the host's screen, which friends never reach.
    if obj.contains_key("availableEditors") {
        obj.insert("availableEditors".into(), json!([]));
    }
    if let Some(observability) = obj.get_mut("observability").and_then(Value::as_object_mut) {
        // Endpoint URLs can carry credentials; the friend's traces go nowhere anyway.
        let logs = observability.remove("logsDirectoryPath");
        observability.clear();
        if let Some(logs) = logs {
            observability.insert("logsDirectoryPath".into(), logs);
        }
        for flag in [
            "localTracingEnabled",
            "otlpTracesEnabled",
            "otlpMetricsEnabled",
            "otlpLogsEnabled",
        ] {
            observability.insert(flag.into(), Value::Bool(false));
        }
    }
}

fn sanitize_settings(policy: &Policy, settings: &mut Value) {
    let Some(obj) = settings.as_object_mut() else {
        return;
    };
    keep_keys(obj, &SETTINGS_KEYS);
    if let Some(instances) = obj
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
    {
        for instance in instances.values_mut() {
            sanitize_provider_instance(instance);
        }
    }
    if let Some(overrides) = obj
        .get_mut("projectSettingsOverrides")
        .and_then(Value::as_object_mut)
    {
        overrides.retain(|project, _| policy.grant.project(project).is_some());
        for project in overrides.values_mut().filter_map(Value::as_object_mut) {
            keep_keys(project, &PROJECT_OVERRIDE_KEYS);
        }
    }
    start_chats_locally(policy, obj);
}

/// A chat in a new worktree needs Git that reaches remotes (`checks::workspace_strategy`).
/// Where that is off, the friend's composer starts new chats in the project's own folder
/// rather than offering one T3 would be refused.
fn start_chats_locally(policy: &Policy, settings: &mut Map<String, Value>) {
    let local = || json!("local");
    if !policy.grant.allows_anywhere(Cap::GitPush) {
        settings.insert("defaultThreadEnvMode".into(), local());
    }
    let overrides = settings
        .entry("projectSettingsOverrides")
        .or_insert_with(|| json!({}));
    let Some(overrides) = overrides.as_object_mut() else {
        return;
    };
    for project in policy.shared_projects().map(|p| p.id.as_str()) {
        if policy.grant.allows(project, Cap::GitPush) {
            continue;
        }
        let project = overrides.entry(project).or_insert_with(|| json!({}));
        if let Some(project) = project.as_object_mut() {
            project.insert("defaultThreadEnvMode".into(), local());
        }
    }
}

fn sanitize_provider_instance(instance: &mut Value) {
    let Some(instance) = instance.as_object_mut() else {
        return;
    };
    keep_keys(instance, &PROVIDER_INSTANCE_KEYS);
    if let Some(config) = instance.get_mut("config").and_then(Value::as_object_mut) {
        keep_keys(config, &PROVIDER_CONFIG_KEYS);
    }
}

pub(crate) fn sanitize_providers(providers: &mut Value) {
    for provider in providers
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        keep_keys(provider, &PROVIDER_KEYS);
        if let Some(auth) = provider.get_mut("auth").and_then(Value::as_object_mut) {
            keep_keys(auth, &PROVIDER_AUTH_KEYS);
        }
    }
}

fn payload(event: &mut Value) -> Option<&mut Map<String, Value>> {
    event.get_mut("payload")?.as_object_mut()
}

/// One `subscribeServerConfig` event. Unknown event types are dropped. A held-off friend gets
/// the snapshot and an empty set of themes (so their client drops the host's), nothing else.
pub(crate) fn filter_config_event(
    policy: &Policy,
    identity: &Identity,
    mut event: Value,
) -> Option<Value> {
    match event["type"].as_str()? {
        "snapshot" => {
            keep_keys(event.as_object_mut()?, &["version", "type", "config"]);
            sanitize_config(policy, identity, &mut event["config"]);
            return Some(event);
        }
        "environmentThemesUpdated" if policy.grant.paused => {
            *payload(&mut event)? = Map::from_iter([("themes".to_owned(), json!([]))]);
        }
        _ if policy.grant.paused => return None,
        "settingsUpdated" => {
            let payload = payload(&mut event)?;
            keep_keys(payload, &["settings"]);
            sanitize_settings(policy, payload.get_mut("settings")?);
        }
        "keybindingsUpdated" => keep_keys(payload(&mut event)?, &["keybindings", "issues"]),
        "providerStatuses" | "providerStatusDeltas" => {
            let payload = payload(&mut event)?;
            keep_keys(payload, &["providers"]);
            sanitize_providers(payload.get_mut("providers")?);
        }
        "environmentThemesUpdated" => keep_keys(payload(&mut event)?, &["themes"]),
        _ => return None,
    }
    keep_keys(event.as_object_mut()?, &EVENT_KEYS);
    Some(event)
}

/// One `subscribeServerLifecycle` event. Unknown event types are dropped. A held-off friend
/// gets the environment only, with neutral values where T3 requires more.
pub(crate) fn filter_lifecycle_event(
    policy: &Policy,
    identity: &Identity,
    mut event: Value,
) -> Option<Value> {
    let kind = event["type"].as_str()?.to_owned();
    let payload = payload(&mut event)?;
    match kind.as_str() {
        // The bootstrap fields name the project and thread the host's server started with,
        // which need not be shared.
        "welcome" => {
            keep_keys(payload, &["environment", "cwd", "projectName"]);
            identity.rewrite_descriptor(payload.get_mut("environment")?, policy.grant);
            if policy.grant.paused {
                payload.insert("cwd".into(), json!(NO_PATH));
                payload.insert("projectName".into(), json!(NO_PROJECT));
            }
        }
        "ready" => {
            keep_keys(payload, &["at", "environment"]);
            identity.rewrite_descriptor(payload.get_mut("environment")?, policy.grant);
        }
        "legacyThreadMigration" if !policy.grant.paused => {
            keep_keys(payload, &["status", "totalThreadCount"])
        }
        _ => return None,
    }
    keep_keys(event.as_object_mut()?, &LIFECYCLE_EVENT_KEYS);
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::{cap_all, edit_access};

    fn identity() -> Identity {
        Identity::new(b"h", b"f", "Host")
    }

    fn provider() -> Value {
        json!({"instanceId": "codex", "driver": "codex", "enabled": true, "installed": true, "version": "1",
            "status": "ready", "checkedAt": "x", "models": [], "slashCommands": [], "skills": [],
            "auth": {"status": "authenticated", "email": "host@example.com", "label": "Pro", "endpoint": "https://proxy"},
            "runtimePaths": {"homePath": "/Users/host/.codex", "shadowHomePath": null},
            "usageLimits": {"x": 1}, "workspaceSnapshots": [{"cwd": "/w/other"}]})
    }

    fn config() -> Value {
        json!({
            "environment": {"environmentId": "real", "label": "machine"},
            "auth": {"policy": "loopback-browser"},
            "cwd": "/srv",
            "directEndpoints": [{"kind": "lan", "httpBaseUrl": "http://192.168.0.2:3773"}],
            "remoteOpenTargets": ["ssh"],
            "shellOlderSettled": true,
            "shellThreadFamilies": true,
            "secretReferences": true,
            "managedPolicy": {"x": 1},
            "scratchWorkspaceRoot": "/Users/host/scratch",
            "lastEventLoopStall": {"cpuCount": 8},
            "futureFeature": {"secret": 1},
            "threadFind": true,
            "availableEditors": ["vscode"],
            "providers": [provider()],
            "observability": {"logsDirectoryPath": "/logs", "localTracingEnabled": true, "otlpTracesUrl": "https://user:pw@otlp",
                "otlpTracesVariable": "OTEL_TOKEN", "otlpTracesEnabled": true, "otlpMetricsEnabled": true},
            "settings": {
                "projectSettingsOverrides": {"p-shared": {"defaultRuntimeMode": "full-access", "threadTitleInstructions": "host notes"},
                    "p-other": {}},
                "projectScriptOverrides": {"p-shared": []},
                "deviceHosts": [{"host": "build-box"}],
                "cloudSpeechCredentials": {"openai": "sk-x"},
                "secretProviders": {"op": {"kind": "1password"}},
                "providerInstances": {"codex": {"driver": "codex", "displayName": "Codex", "environment": {"OPENAI_API_KEY": "sk"},
                    "config": {"enabled": true, "customModels": [], "binaryPath": "/opt/codex", "apiKey": "sk"}}},
                "defaultRuntimeMode": "full-access",
            },
        })
    }

    #[test]
    fn config_keeps_only_what_the_client_reads() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut c = config();
        sanitize_config(&policy, &identity(), &mut c);
        assert_eq!(
            c["environment"]["environmentId"],
            identity().environment_id.as_str()
        );
        assert_eq!(c["environment"]["label"], "Host");
        for key in [
            "directEndpoints",
            "remoteOpenTargets",
            "shellOlderSettled",
            "shellThreadFamilies",
            "secretReferences",
            "managedPolicy",
            "scratchWorkspaceRoot",
            "lastEventLoopStall",
            "futureFeature",
        ] {
            assert!(c.get(key).is_none(), "{key}");
        }
        assert_eq!(c["threadFind"], true);
        assert_eq!(c["availableEditors"], json!([]));
        let settings = &c["settings"];
        for key in [
            "projectScriptOverrides",
            "deviceHosts",
            "cloudSpeechCredentials",
            "secretProviders",
        ] {
            assert!(settings.get(key).is_none(), "{key}");
        }
        // No project lets the friend make worktrees: new chats start in the project's folder.
        assert_eq!(
            settings["projectSettingsOverrides"],
            json!({"p-shared": {"defaultRuntimeMode": "full-access", "defaultThreadEnvMode": "local"},
                "p-ro": {"defaultThreadEnvMode": "local"}})
        );
        assert_eq!(settings["defaultThreadEnvMode"], "local");
        assert_eq!(
            settings["providerInstances"],
            json!({"codex": {"driver": "codex", "displayName": "Codex", "config": {"enabled": true, "customModels": []}}})
        );
        assert_eq!(settings["defaultRuntimeMode"], "full-access");
        let provider = &c["providers"][0];
        assert_eq!(provider["auth"], json!({"status": "authenticated"}));
        for key in ["runtimePaths", "usageLimits", "workspaceSnapshots"] {
            assert!(provider.get(key).is_none(), "{key}");
        }
        assert_eq!(
            c["observability"],
            json!({"logsDirectoryPath": "/logs", "localTracingEnabled": false, "otlpTracesEnabled": false,
                "otlpMetricsEnabled": false, "otlpLogsEnabled": false})
        );
    }

    #[test]
    fn new_chats_start_in_worktrees_only_where_git_reaches_remotes() {
        use crate::grant::GitAccess;
        let mut grant = fixtures::grant();
        edit_access(&mut grant, "p-shared", |a| a.git = GitAccess::LocalAndPush);
        let world = fixtures::world();
        let mut settings = json!({"defaultThreadEnvMode": "worktree",
            "projectSettingsOverrides": {"p-shared": {"defaultThreadEnvMode": "worktree"}}});
        sanitize_settings(&Policy::new(&grant, &world), &mut settings);
        assert_eq!(
            settings,
            json!({"defaultThreadEnvMode": "worktree", "projectSettingsOverrides": {
                "p-shared": {"defaultThreadEnvMode": "worktree"}, "p-ro": {"defaultThreadEnvMode": "local"}}})
        );
        // The approval cap holds Git off, worktrees with it.
        cap_all(&mut grant);
        sanitize_settings(&Policy::new(&grant, &world), &mut settings);
        assert_eq!(settings["defaultThreadEnvMode"], "local");
        assert_eq!(
            settings["projectSettingsOverrides"]["p-shared"]["defaultThreadEnvMode"],
            "local"
        );
    }

    #[test]
    fn config_stream_events() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let snapshot = filter_config_event(
            &policy,
            &identity(),
            json!({"version": 1, "type": "snapshot", "config": config(), "extra": 1}),
        )
        .unwrap();
        assert!(snapshot["config"].get("directEndpoints").is_none());
        assert!(snapshot.get("extra").is_none());
        let settings = json!({"version": 1, "type": "settingsUpdated", "payload": {"settings": {
            "projectSettingsOverrides": {"p-other": {"defaultRuntimeMode": "full-access"}}, "deviceHosts": []}}});
        let settings = filter_config_event(&policy, &identity(), settings).unwrap();
        assert_eq!(
            settings["payload"]["settings"],
            json!({"defaultThreadEnvMode": "local", "projectSettingsOverrides": {
                "p-shared": {"defaultThreadEnvMode": "local"}, "p-ro": {"defaultThreadEnvMode": "local"}}})
        );
        let statuses = json!({"version": 1, "type": "providerStatusDeltas", "payload": {"providers": [provider()]}});
        let statuses = filter_config_event(&policy, &identity(), statuses).unwrap();
        assert!(
            statuses["payload"]["providers"][0]["auth"]
                .get("email")
                .is_none()
        );
        for dropped in [
            json!({"version": 1, "type": "usageLimitSourcesUpdated", "payload": {"sources": {}}}),
            json!({"version": 1, "type": "newSecretThing"}),
            json!({"version": 1, "type": "settingsUpdated"}),
        ] {
            assert!(
                filter_config_event(&policy, &identity(), dropped.clone()).is_none(),
                "{dropped}"
            );
        }
    }

    #[test]
    fn lifecycle_events_carry_the_synthetic_environment() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let welcome = json!({"version": 1, "sequence": 0, "type": "welcome", "payload": {
            "environment": {"environmentId": "real", "label": "machine"}, "cwd": "/", "projectName": "x",
            "bootstrapProjectId": "p-other", "bootstrapThreadId": "t-hidden", "bootstrapThreadCreated": true}});
        let welcome = filter_lifecycle_event(&policy, &identity(), welcome).unwrap();
        assert_eq!(
            welcome["payload"]["environment"]["environmentId"],
            identity().environment_id.as_str()
        );
        assert!(welcome["payload"].get("bootstrapProjectId").is_none());
        assert!(welcome["payload"].get("bootstrapThreadCreated").is_none());
        let ready = json!({"version": 1, "sequence": 1, "type": "ready", "payload": {"at": "x", "environment": {"environmentId": "real"},
            "updateOutcome": {"log": "/Users/host"}}});
        let ready = filter_lifecycle_event(&policy, &identity(), ready).unwrap();
        assert_eq!(ready["payload"]["environment"]["label"], "Host");
        assert!(ready["payload"].get("updateOutcome").is_none());
        assert!(
            filter_lifecycle_event(
                &policy,
                &identity(),
                json!({"type": "ready", "payload": {}})
            )
            .is_none()
        );
        assert!(
            filter_lifecycle_event(
                &policy,
                &identity(),
                json!({"type": "other", "payload": {}})
            )
            .is_none()
        );
    }
}
