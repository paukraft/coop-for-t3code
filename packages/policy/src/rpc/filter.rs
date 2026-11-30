//! What reaches the friend of an answer the proxy forwarded: per request, chosen when the
//! request was authorized.

use super::repository::{GitAnswer, confine};
use super::request::Orphan;
use crate::config::{
    filter_config_event, filter_lifecycle_event, sanitize_config, sanitize_providers,
};
use crate::grant::TerminalAccess;
use crate::identity::Identity;
use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::policy::{Denial, Policy};
use crate::sandbox::canonical_path;
use crate::shell::{ShellView, filter_item, filter_snapshot, keep_keys, sanitize_thread};
use crate::world::LocalServer;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug)]
pub(crate) enum Filter {
    /// Forwarded unchanged: the request itself was the check.
    None,
    Config,
    ConfigStream,
    /// `server.refreshProviders`: the provider statuses as the config carries them.
    Providers,
    Lifecycle,
    Shell(ShellView),
    ArchivedShell,
    SearchThreads,
    /// A record keyed by thread id (`getThreadTitles`, `getThreadLinkMetadata`).
    ThreadRecord,
    ThreadFamily,
    WorktreeThreadIds,
    /// `filesystem.getMetadata` sent on with the paths inside the share only: where each path
    /// asked for went (`None`: answered here as T3 answers a missing one, `null`).
    Metadata(Vec<Option<usize>>),
    /// Listings and searches of `cwd`: the `list` entries whose `path` (relative to `cwd`) lies
    /// inside the share. Nested projects that are not shared stay out.
    Entries {
        cwd: String,
        list: &'static str,
    },
    /// `filesystem.browse`: the entries whose `fullPath` lies inside the share.
    Browse,
    TerminalMetadata,
    LocalServers,
    PreviewEvents,
    /// A `thread.create` / `thread.fork` that, once it succeeds, belongs to the friend.
    Created {
        project: ProjectId,
        thread: ThreadId,
    },
    /// `launchThread`: the answer must name the requested thread; a new one becomes the friend's.
    Launch {
        project: ProjectId,
        thread: ThreadId,
        new: bool,
    },
    /// A Git answer, whose paths start at `base` (see `repository`).
    Repository {
        base: String,
        answer: GitAnswer,
    },
    /// `page`: the folder an HTML page lies in, as named, whose files T3 serves as the page's
    /// sub-resources under the same token.
    AssetUrl {
        page: Option<PathBuf>,
    },
    UploadUrl,
    /// `thread.delete`: once T3 has deleted the chats, their worktree is no one's.
    Deleted(Orphan),
    /// `vcs.createWorktree` from `project`'s repository: T3 made a fresh folder for it.
    Worktree {
        project: ProjectId,
    },
}

/// What a successful answer changes beyond itself.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Created {
        project: ProjectId,
        thread: ThreadId,
    },
    Minted {
        url: String,
        expires_at_ms: Option<u64>,
        page: Option<PathBuf>,
    },
    Uploading {
        attachment_id: String,
    },
    /// T3 created this worktree (canonical, new) from the project's repository for the friend.
    Worktree {
        project: ProjectId,
        path: PathBuf,
    },
    /// The friend deleted the chats that alone used this worktree.
    Orphaned(Orphan),
}

impl Filter {
    /// One stream chunk's values; those the friend may not see are left out.
    pub(crate) fn chunk(
        &mut self,
        policy: &Policy,
        identity: &Identity,
        values: Vec<Value>,
    ) -> Vec<Value> {
        if let Filter::Shell(view) = self {
            return values
                .into_iter()
                .filter_map(|v| filter_item(policy, view, v))
                .collect();
        }
        let keep = |value: Value| -> Option<Value> {
            match self {
                Filter::None => Some(value),
                Filter::ConfigStream => filter_config_event(policy, identity, value),
                Filter::Lifecycle => filter_lifecycle_event(policy, identity, value),
                Filter::TerminalMetadata => terminal_event(policy, value),
                Filter::LocalServers => Some(local_servers(policy, value)),
                Filter::PreviewEvents => {
                    thread_visible(policy, &value["threadId"]).then_some(value)
                }
                Filter::Repository {
                    base,
                    answer: GitAnswer::StatusEvents,
                } => {
                    let mut value = value;
                    confine(policy, base, GitAnswer::StatusEvents, &mut value);
                    Some(value)
                }
                // Unary answers never stream; a chunk for one is not trusted.
                _ => None,
            }
        };
        values.into_iter().filter_map(keep).collect()
    }

    /// A successful answer, rewritten in place. An error replaces it with a denial.
    pub(crate) fn success(
        &self,
        policy: &Policy,
        identity: &Identity,
        value: &mut Value,
    ) -> Result<Vec<Effect>, Denial> {
        match self {
            Filter::Config => sanitize_config(policy, identity, value),
            Filter::Providers => {
                let result = value.as_object_mut().ok_or_else(Denial::not_shared)?;
                keep_keys(result, &["providers"]);
                sanitize_providers(result.get_mut("providers").ok_or_else(Denial::not_shared)?);
            }
            Filter::ArchivedShell => {
                filter_snapshot(policy, value);
            }
            // Hidden matches still count against the limit T3 applied, so a short page hints
            // that the host has other chats matching the query; the rows themselves never show.
            Filter::SearchThreads => {
                let result = value.as_object_mut().ok_or_else(Denial::not_shared)?;
                // `threads` only answers `olderSettledBefore`, which the proxy strips.
                keep_keys(result, &["matches", "snapshotSequence"]);
                if let Some(matches) = result.get_mut("matches").and_then(Value::as_array_mut) {
                    matches.retain(|m| match_visible(policy, m));
                    for found in matches.iter_mut().filter_map(Value::as_object_mut) {
                        keep_keys(found, &SEARCH_MATCH_KEYS);
                    }
                }
            }
            Filter::ThreadRecord => {
                if let Some(record) = value.as_object_mut() {
                    record.retain(|id, _| policy.thread(id).is_some());
                }
            }
            Filter::ThreadFamily => {
                if let Some(list) = value.get_mut("threads").and_then(Value::as_array_mut) {
                    list.retain_mut(|thread| {
                        let chat = thread["id"].as_str().and_then(|id| policy.thread(id));
                        if let Some(access) = chat {
                            sanitize_thread(access.chat, thread);
                        }
                        chat.is_some()
                    });
                }
            }
            Filter::WorktreeThreadIds => {
                if let Some(list) = value.get_mut("threadIds").and_then(Value::as_array_mut) {
                    list.retain(|id| thread_visible(policy, id));
                }
            }
            Filter::Metadata(slots) => {
                let entries = value["entries"].as_array().ok_or_else(Denial::not_shared)?;
                let merged: Vec<Value> = slots
                    .iter()
                    .map(|slot| slot.and_then(|i| entries.get(i)).cloned())
                    .map(Option::unwrap_or_default)
                    .collect();
                *value = json!({ "entries": merged });
            }
            Filter::Entries { cwd, list } => {
                if let Some(entries) = value.get_mut(*list).and_then(Value::as_array_mut) {
                    let sandbox = policy.sandbox();
                    entries.retain(|entry| {
                        entry["path"]
                            .as_str()
                            .is_some_and(|path| sandbox.resolve_in(cwd, path).is_some())
                    });
                }
            }
            Filter::Browse => {
                if let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) {
                    let sandbox = policy.sandbox();
                    entries.retain(|entry| {
                        entry["fullPath"]
                            .as_str()
                            .is_some_and(|path| sandbox.resolve(path).is_some())
                    });
                }
            }
            Filter::Created { project, thread } => {
                return Ok(vec![Effect::Created {
                    project: project.clone(),
                    thread: thread.clone(),
                }]);
            }
            Filter::Launch {
                project,
                thread,
                new,
            } => {
                // T3 can answer a launch with an earlier one's thread (a replayed command id).
                if value["threadId"].as_str() != Some(thread.as_str()) {
                    return Err(Denial::not_shared());
                }
                return Ok(if *new {
                    vec![Effect::Created {
                        project: project.clone(),
                        thread: thread.clone(),
                    }]
                } else {
                    vec![]
                });
            }
            Filter::AssetUrl { page } => {
                return minted(value, "/api/assets/", page.clone()).map(|m| vec![m]);
            }
            Filter::UploadUrl => {
                let attachment_id = value["attachmentId"]
                    .as_str()
                    .filter(|id| is_canonical(id))
                    .ok_or_else(Denial::not_shared)?;
                return Ok(vec![
                    Effect::Uploading {
                        attachment_id: attachment_id.to_owned(),
                    },
                    minted(value, "/api/attachments/upload/", None)?,
                ]);
            }
            Filter::Deleted(orphan) => return Ok(vec![Effect::Orphaned(orphan.clone())]),
            Filter::Repository { base, answer } => confine(policy, base, *answer, value),
            Filter::Worktree { project } => {
                let created = value.pointer("/worktree/path").and_then(Value::as_str);
                return Ok(created
                    .and_then(canonical_path)
                    .filter(|path| policy.sandbox().claims_nothing(path))
                    .map(|path| Effect::Worktree {
                        project: project.clone(),
                        path,
                    })
                    .into_iter()
                    .collect());
            }
            // Streams end with a void success.
            Filter::None
            | Filter::ConfigStream
            | Filter::Lifecycle
            | Filter::Shell(_)
            | Filter::TerminalMetadata
            | Filter::LocalServers
            | Filter::PreviewEvents => {}
        }
        Ok(Vec::new())
    }
}

/// `OrchestrationThreadSearchMatch` fields.
const SEARCH_MATCH_KEYS: [&str; 8] = [
    "threadId",
    "projectId",
    "source",
    "snippet",
    "messageCreatedAt",
    "quality",
    "hits",
    "messageId",
];

fn thread_visible(policy: &Policy, id: &Value) -> bool {
    id.as_str().is_some_and(|id| policy.thread(id).is_some())
}

/// A search match on a visible thread, naming that thread's project.
pub(crate) fn match_visible(policy: &Policy, found: &Value) -> bool {
    found["threadId"]
        .as_str()
        .and_then(|id| policy.thread(id))
        .is_some_and(|access| found["projectId"].as_str() == Some(access.project_id.as_str()))
}

/// A signed URL T3 minted for this friend, which the HTTP policy then lets through.
fn minted(value: &Value, prefix: &str, page: Option<PathBuf>) -> Result<Effect, Denial> {
    let url = value["relativeUrl"]
        .as_str()
        .filter(|u| u.starts_with(prefix) && is_canonical(u))
        .ok_or_else(Denial::not_shared)?;
    Ok(Effect::Minted {
        url: url.to_owned(),
        expires_at_ms: value["expiresAt"].as_u64(),
        page,
    })
}

fn terminal_event(policy: &Policy, mut event: Value) -> Option<Value> {
    if policy.grant.terminal < TerminalAccess::View {
        return None;
    }
    match event["type"].as_str()? {
        "snapshot" => {
            event["terminals"]
                .as_array_mut()?
                .retain(|t| thread_visible(policy, &t["threadId"]));
            Some(event)
        }
        "upsert" => thread_visible(policy, &event["terminal"]["threadId"]).then_some(event),
        "remove" => thread_visible(policy, &event["threadId"]).then_some(event),
        _ => None,
    }
}

/// Servers on ports the friend may tunnel to, untied from chats they can't see.
fn local_servers(policy: &Policy, mut list: Value) -> Value {
    if let Some(servers) = list.get_mut("servers").and_then(Value::as_array_mut) {
        servers.retain(|s| LocalServer::from_json(s).is_some_and(|s| policy.server_shared(&s)));
        for server in servers {
            for owner in ["terminal", "agent"] {
                if !server[owner].is_null() && !thread_visible(policy, &server[owner]["threadId"]) {
                    server[owner] = Value::Null;
                }
            }
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::test_support::share_dev_servers;
    use serde_json::json;

    fn identity() -> Identity {
        Identity::new(b"h", b"f", "Host")
    }

    #[test]
    fn search_results_lose_hidden_threads() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut value = json!({"matches": [
                {"threadId": "t-shared", "projectId": "p-shared", "snippet": "a", "extra": "x"},
                {"threadId": "t-hidden", "projectId": "p-other", "snippet": "secret"},
                {"threadId": "t-ro", "projectId": "p-other", "snippet": "mislabelled"}],
            "threads": [{"id": "t-hidden"}, {"id": "t-ro"}], "snapshotSequence": 4, "futureCounts": 9});
        Filter::SearchThreads
            .success(&policy, &identity(), &mut value)
            .unwrap();
        assert_eq!(
            value,
            json!({"matches": [{"threadId": "t-shared", "projectId": "p-shared", "snippet": "a"}], "snapshotSequence": 4})
        );
    }

    #[test]
    fn records_and_families_keep_visible_threads() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut titles = json!({"t-shared": "a", "t-hidden": "b", "t-unknown": "c"});
        Filter::ThreadRecord
            .success(&policy, &identity(), &mut titles)
            .unwrap();
        assert_eq!(titles, json!({"t-shared": "a"}));
        let mut family = json!({"snapshotSequence": 1, "threads": [{"id": "t-shared"}, {"id": "t-sub"}, {"id": "t-hidden-sub"}]});
        Filter::ThreadFamily
            .success(&policy, &identity(), &mut family)
            .unwrap();
        assert_eq!(
            family["threads"],
            json!([{"id": "t-shared"}, {"id": "t-sub"}])
        );
        let mut ids = json!({"threadIds": ["t-hidden", "t-ro"]});
        Filter::WorktreeThreadIds
            .success(&policy, &identity(), &mut ids)
            .unwrap();
        assert_eq!(ids, json!({"threadIds": ["t-ro"]}));
    }

    #[test]
    fn terminal_metadata_needs_the_terminal_grant_and_a_visible_thread() {
        let mut grant = fixtures::grant();
        let world = fixtures::world();
        let snapshot = json!({"type": "snapshot", "terminals": [{"threadId": "t-shared"}, {"threadId": "t-hidden"}]});
        let mut filter = Filter::TerminalMetadata;
        assert!(
            filter
                .chunk(
                    &Policy::new(&grant, &world),
                    &identity(),
                    vec![snapshot.clone()]
                )
                .is_empty()
        );
        grant.terminal = TerminalAccess::View;
        let policy = Policy::new(&grant, &world);
        let kept = filter.chunk(
            &policy,
            &identity(),
            vec![
                snapshot,
                json!({"type": "upsert", "terminal": {"threadId": "t-hidden"}}),
                json!({"type": "remove", "threadId": "t-ro", "terminalId": "x"}),
                json!({"type": "mystery"}),
            ],
        );
        assert_eq!(
            kept,
            vec![
                json!({"type": "snapshot", "terminals": [{"threadId": "t-shared"}]}),
                json!({"type": "remove", "threadId": "t-ro", "terminalId": "x"})
            ]
        );
    }

    #[test]
    fn discovered_servers_and_previews_are_filtered() {
        let mut grant = fixtures::grant();
        share_dev_servers(&mut grant);
        let host = fixtures::Host::new();
        let world = host.world;
        let policy = Policy::new(&grant, &world);
        let kept = Filter::LocalServers.chunk(&policy, &identity(), vec![fixtures::servers_list()]);
        let ports: Vec<_> = kept[0]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["port"].as_u64().unwrap())
            .collect();
        assert_eq!(ports, [5173]);
        let previews = Filter::PreviewEvents.chunk(
            &policy,
            &identity(),
            vec![
                json!({"threadId": "t-hidden"}),
                json!({"threadId": "t-sub"}),
            ],
        );
        assert_eq!(previews, vec![json!({"threadId": "t-sub"})]);
    }

    #[test]
    fn discovered_servers_lose_ties_to_hidden_chats() {
        let mut grant = fixtures::grant();
        grant.shared_ports.insert(3000);
        let world = fixtures::world();
        let policy = Policy::new(&grant, &world);
        let kept = Filter::LocalServers.chunk(&policy, &identity(), vec![fixtures::servers_list()]);
        let servers = kept[0]["servers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["port"], 3000);
        assert_eq!(servers[0]["terminal"], Value::Null);
        assert_eq!(servers[0]["agent"], Value::Null, "t-hidden's");
    }

    #[test]
    fn unary_filters_drop_unexpected_chunks() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        for mut filter in [
            Filter::Config,
            Filter::ThreadRecord,
            Filter::AssetUrl { page: None },
            Filter::ArchivedShell,
        ] {
            assert!(
                filter
                    .chunk(&policy, &identity(), vec![json!({"secret": 1})])
                    .is_empty(),
                "{filter:?}"
            );
        }
    }

    #[test]
    fn launch_must_answer_with_the_requested_thread() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let launch = Filter::Launch {
            project: ProjectId::new("p-shared"),
            thread: ThreadId::new("t-new"),
            new: true,
        };
        let mut answer = json!({"threadId": "t-new", "resumed": false, "projection": {}});
        assert_eq!(
            launch.success(&policy, &identity(), &mut answer),
            Ok(vec![Effect::Created {
                project: ProjectId::new("p-shared"),
                thread: ThreadId::new("t-new")
            }])
        );
        let mut replayed =
            json!({"threadId": "t-hidden", "resumed": false, "projection": {"secret": 1}});
        assert_eq!(
            launch.success(&policy, &identity(), &mut replayed),
            Err(Denial::not_shared())
        );
    }

    #[test]
    fn minted_urls_must_be_asset_or_upload_routes() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut asset = json!({"relativeUrl": "/api/assets/k/sig", "expiresAt": 5});
        assert_eq!(
            Filter::AssetUrl { page: None }.success(&policy, &identity(), &mut asset),
            Ok(vec![Effect::Minted {
                url: "/api/assets/k/sig".into(),
                expires_at_ms: Some(5),
                page: None,
            }])
        );
        let mut wrong = json!({"relativeUrl": "/api/orchestration/shell"});
        assert!(
            Filter::AssetUrl { page: None }
                .success(&policy, &identity(), &mut wrong)
                .is_err()
        );
        let mut upload = json!({"attachmentId": "pending-x", "relativeUrl": "/api/attachments/upload/tok", "expiresAt": 9});
        let effects = Filter::UploadUrl
            .success(&policy, &identity(), &mut upload)
            .unwrap();
        assert_eq!(
            effects[0],
            Effect::Uploading {
                attachment_id: "pending-x".into()
            }
        );
    }
}
