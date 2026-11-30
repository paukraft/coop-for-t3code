//! The host's own subscriptions that keep its [`World`] mirrored: `orchestration.subscribeShell`
//! without omissions and `subscribeDiscoveredLocalServers`, on a `/ws` the glue opens with the
//! host's credential, and the archived chats the shell stream leaves out
//! (`orchestration.getArchivedShellSnapshot`, first asked once the shell snapshot is in, so it is
//! no older, and again whenever a chat leaves the stream: T3 reports an archive as a removal).
//! Frames in, acknowledgements and requests out.
//!
//! A chat known as archived that the archive lacks is not necessarily deleted: it may be
//! unarchived, its update still on its way, as T3 does not order the stream with its answers.
//! `orchestration.getThreadTitles` tells, in whatever order: it has every chat but deleted ones,
//! and T3 neither restores a deleted chat nor reuses its id.

use super::frame::{self, RequestId, ServerMessage};
use crate::ids::ThreadId;
use crate::world::{MirrorError, World};
use serde_json::{Value, json};
use std::fmt;

const SHELL: &str = "coop-shell";
const SERVERS: &str = "coop-servers";

/// Refreshes the archived chats, one refresh at a time: first after the shell snapshot, then
/// when a chat leaves the stream.
#[derive(Debug, Default)]
pub struct Feed {
    shell: bool,
    archived: bool,
    /// The number of the latest request.
    asked: u64,
    /// The refresh's request in flight, if any.
    asking: Option<Asking>,
    /// A chat left the stream since the refresh began, which its answers may predate: refresh
    /// again once it finishes. Not told by sequence, as T3 reads a chat later than the event
    /// whose sequence its removal carries.
    again: bool,
}

#[derive(Debug)]
enum Asking {
    Archive,
    /// Which of the chats the archive lacks still exist.
    Titles(Vec<ThreadId>),
}

impl Asking {
    fn id(&self, number: u64) -> String {
        match self {
            Asking::Archive => format!("coop-archived-{number}"),
            Asking::Titles(_) => format!("coop-titles-{number}"),
        }
    }

    fn request(&self, number: u64) -> String {
        let (tag, payload) = match self {
            Asking::Archive => ("orchestration.getArchivedShellSnapshot", json!({})),
            Asking::Titles(threads) => {
                let ids: Vec<&str> = threads.iter().map(ThreadId::as_str).collect();
                ("orchestration.getThreadTitles", json!({"threadIds": ids}))
            }
        };
        request(&self.id(number), tag, payload)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FeedOutput {
    /// Frames for the host's T3 server, in order.
    pub upstream: Vec<String>,
    /// The world changed.
    pub changed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FeedError {
    /// T3 sent something that is not Effect RPC.
    Malformed,
    Mirror(MirrorError),
    /// A subscription ended, failed, or the socket broke down; the feed must start over.
    Ended,
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedError::Malformed => f.write_str("malformed frame"),
            FeedError::Mirror(error) => error.fmt(f),
            FeedError::Ended => f.write_str("subscription ended"),
        }
    }
}

impl std::error::Error for FeedError {}

impl Feed {
    pub fn new() -> Feed {
        Feed::default()
    }

    /// The requests that open the feed, to send first on a fresh socket.
    pub fn requests() -> [String; 2] {
        [
            request(SHELL, "orchestration.subscribeShell", json!({})),
            request(SERVERS, "subscribeDiscoveredLocalServers", json!({})),
        ]
    }

    /// Whether a whole shell snapshot and the archived chats have been applied: until then the
    /// world is not the host's (an archived chat still using a folder must count).
    pub fn synced(&self) -> bool {
        self.shell && self.archived
    }

    /// One frame from the host's T3 server, applied to `world`.
    pub fn on_frame(&mut self, world: &mut World, text: &str) -> Result<FeedOutput, FeedError> {
        let mut out = FeedOutput::default();
        for message in frame::parse_server_frame(text).map_err(|_| FeedError::Malformed)? {
            match message {
                ServerMessage::Chunk { id, values } => {
                    let RequestId::Text(name) = &id else {
                        return Err(FeedError::Malformed);
                    };
                    match name.as_str() {
                        SHELL => values
                            .iter()
                            .try_for_each(|item| self.shell_item(world, item, &mut out)),
                        SERVERS => values
                            .iter()
                            .try_for_each(|list| world.set_local_servers(list)),
                        _ => return Err(FeedError::Malformed),
                    }
                    .map_err(FeedError::Mirror)?;
                    out.changed |= !values.is_empty();
                    out.upstream.push(frame::ack(&id).to_string());
                }
                ServerMessage::Pong => {}
                ServerMessage::Exit {
                    id: RequestId::Text(name),
                    exit,
                } if frame::is_success(&exit) => {
                    let asking = self
                        .asking
                        .take_if(|asking| asking.id(self.asked) == name)
                        .ok_or(FeedError::Ended)?;
                    self.answered(world, asking, &exit["value"], &mut out)
                        .map_err(FeedError::Mirror)?;
                }
                ServerMessage::Exit { .. }
                | ServerMessage::Defect(_)
                | ServerMessage::ProtocolError(_) => return Err(FeedError::Ended),
            }
        }
        Ok(out)
    }

    fn shell_item(
        &mut self,
        world: &mut World,
        item: &Value,
        out: &mut FeedOutput,
    ) -> Result<(), MirrorError> {
        world.apply_shell_item(item)?;
        // An enrichment snapshot (with resolved roots) is not the whole state.
        if item["kind"] == "snapshot" && item.get("resolvedRepositoryIdentityRoots").is_none() {
            self.shell = true;
            // Not before: a chat archived between the two reads would be in neither. T3 sends
            // one whole snapshot per subscription.
            if !self.archived && self.asking.is_none() {
                self.refresh(out);
            }
        }
        // T3 reports an archive as a removal from the stream, its only sign when the chat was
        // archived before the stream had it.
        if item["kind"] == "thread.removed" && item["location"] == "active" {
            if self.asking.is_some() {
                self.again = true;
            } else {
                self.refresh(out);
            }
        }
        Ok(())
    }

    /// The answer to `asking`: asks for the refresh's next request, or for the next refresh.
    fn answered(
        &mut self,
        world: &mut World,
        asking: Asking,
        answer: &Value,
        out: &mut FeedOutput,
    ) -> Result<(), MirrorError> {
        let missing = match asking {
            Asking::Archive => {
                let missing = world.apply_archived_snapshot(answer)?;
                self.archived = true;
                missing
            }
            Asking::Titles(asked) => {
                world.forget_deleted(&asked, answer)?;
                Vec::new()
            }
        };
        out.changed = true;
        if !missing.is_empty() {
            self.ask(Asking::Titles(missing), out);
        } else if self.again {
            self.refresh(out);
        }
        Ok(())
    }

    fn refresh(&mut self, out: &mut FeedOutput) {
        self.again = false;
        self.ask(Asking::Archive, out);
    }

    fn ask(&mut self, asking: Asking, out: &mut FeedOutput) {
        self.asked += 1;
        out.upstream.push(asking.request(self.asked));
        self.asking = Some(asking);
    }
}

fn request(id: &str, tag: &str, payload: Value) -> String {
    json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": []}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{servers_list, snapshot_item, thread_shell, world_snapshot};
    use crate::sandbox::Sandbox;
    use crate::world::Location;

    fn chunk(id: &str, values: Value) -> String {
        json!({"_tag": "Chunk", "requestId": id, "values": values}).to_string()
    }

    fn success(id: String, value: Value) -> String {
        json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Success", "value": value}})
            .to_string()
    }

    fn archived_answer(number: u64, threads: &[Value]) -> String {
        success(
            format!("coop-archived-{number}"),
            json!({"schemaVersion": 1, "snapshotSequence": 20, "projects": [], "threads": threads}),
        )
    }

    fn titles_answer(number: u64, titles: Value) -> String {
        success(format!("coop-titles-{number}"), titles)
    }

    fn refusal(id: &str) -> String {
        json!({"_tag": "Exit", "requestId": id, "exit": {"_tag": "Failure", "cause": []}})
            .to_string()
    }

    fn archived(id: &str) -> Value {
        thread_shell(id, "p-shared", None)
    }

    fn removal(sequence: u64, id: &str) -> String {
        chunk(
            SHELL,
            json!([{"kind": "thread.removed", "sequence": sequence, "location": "active", "threadId": id}]),
        )
    }

    fn update(sequence: u64, thread: Value) -> String {
        chunk(
            SHELL,
            json!([{"kind": "thread.updated", "sequence": sequence, "location": "active", "thread": thread}]),
        )
    }

    /// The one request in `out`, if any: its id, tag and payload.
    fn asks(out: &FeedOutput) -> Option<(String, String, Value)> {
        let requests: Vec<Value> = out
            .upstream
            .iter()
            .map(|frame| serde_json::from_str(frame).unwrap())
            .filter(|frame: &Value| frame["_tag"] == "Request")
            .collect();
        assert!(requests.len() <= 1, "{requests:?}");
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        requests
            .first()
            .map(|r| (text(&r["id"]), text(&r["tag"]), r["payload"].clone()))
    }

    fn archive_request(number: u64) -> Option<(String, String, Value)> {
        Some((
            format!("coop-archived-{number}"),
            "orchestration.getArchivedShellSnapshot".into(),
            json!({}),
        ))
    }

    fn titles_request(number: u64, id: &str) -> Option<(String, String, Value)> {
        Some((
            format!("coop-titles-{number}"),
            "orchestration.getThreadTitles".into(),
            json!({"threadIds": [id]}),
        ))
    }

    /// After a refresh that found `archived_threads`.
    fn synced_with(mut snapshot: Value, archived_threads: &[Value]) -> (Feed, World) {
        snapshot["archivedThreads"] = json!([]);
        let (mut feed, mut world) = (Feed::new(), World::default());
        let out = feed
            .on_frame(&mut world, &chunk(SHELL, json!([snapshot_item(snapshot)])))
            .unwrap();
        assert_eq!(asks(&out), archive_request(1));
        let out = feed
            .on_frame(&mut world, &archived_answer(1, archived_threads))
            .unwrap();
        assert_eq!(asks(&out), None);
        assert!(feed.synced());
        (feed, world)
    }

    fn synced() -> (Feed, World) {
        synced_with(world_snapshot(), &[])
    }

    /// T3 reports an archive as a removal from the stream.
    #[test]
    fn archive_then_unarchive_on_one_connection() {
        let (mut feed, mut world) = synced();
        let since = world.known_since("t-shared");
        let out = feed.on_frame(&mut world, &removal(11, "t-shared")).unwrap();
        assert_eq!(asks(&out), archive_request(2));
        assert_eq!(
            world.thread("t-shared").unwrap().location,
            Location::Archive,
            "kept until the archive says"
        );
        feed.on_frame(&mut world, &archived_answer(2, &[archived("t-shared")]))
            .unwrap();
        assert_eq!(
            world.thread("t-shared").unwrap().location,
            Location::Archive
        );
        assert_eq!(world.known_since("t-shared"), since);
        feed.on_frame(&mut world, &update(12, archived("t-shared")))
            .unwrap();
        assert_eq!(world.thread("t-shared").unwrap().location, Location::Active);
        assert_eq!(world.known_since("t-shared"), since);
    }

    #[test]
    fn one_refresh_runs_at_a_time_and_deletions_stay_gone() {
        let (mut feed, mut world) = synced();
        let out = feed.on_frame(&mut world, &removal(11, "t-shared")).unwrap();
        assert_eq!(asks(&out), archive_request(2));
        // While the archive is read.
        let out = feed.on_frame(&mut world, &removal(12, "t-ro")).unwrap();
        assert_eq!(asks(&out), None);
        let out = feed
            .on_frame(&mut world, &archived_answer(2, &[archived("t-shared")]))
            .unwrap();
        assert_eq!(asks(&out), titles_request(3, "t-ro"));
        assert!(world.thread("t-ro").is_some());
        let out = feed
            .on_frame(&mut world, &titles_answer(3, json!({})))
            .unwrap();
        assert!(out.changed && world.thread("t-ro").is_none());
        assert_eq!(world.known_since("t-ro"), None);
        assert_eq!(asks(&out), archive_request(4));

        // While the titles are read.
        let out = feed.on_frame(&mut world, &archived_answer(4, &[])).unwrap();
        assert_eq!(asks(&out), titles_request(5, "t-shared"));
        let out = feed.on_frame(&mut world, &removal(13, "t-hidden")).unwrap();
        assert_eq!(asks(&out), None);
        let out = feed
            .on_frame(&mut world, &titles_answer(5, json!({})))
            .unwrap();
        assert!(world.thread("t-shared").is_none() && world.thread("t-hidden").is_some());
        assert_eq!(asks(&out), archive_request(6));
        let out = feed
            .on_frame(&mut world, &archived_answer(6, &[archived("t-hidden")]))
            .unwrap();
        assert_eq!(asks(&out), None, "nothing left since");

        // An answer to a request no longer in flight ends the feed.
        assert_eq!(
            feed.on_frame(&mut world, &archived_answer(2, &[archived("t-shared")])),
            Err(FeedError::Ended)
        );
        assert!(world.thread("t-shared").is_none());
    }

    /// A chat archived before its first update reached the feed: its removal is the only sign.
    #[test]
    fn unknown_removals_read_the_archive_too() {
        let (mut feed, mut world) = synced();
        let out = feed.on_frame(&mut world, &removal(11, "t-new")).unwrap();
        assert_eq!(asks(&out), archive_request(2));
        feed.on_frame(&mut world, &archived_answer(2, &[archived("t-new")]))
            .unwrap();
        assert_eq!(world.thread("t-new").unwrap().location, Location::Archive);
    }

    /// A hidden chat known as archived shares a visible chat's worktree, and the archive lacks
    /// it: the folder opens only once T3 says the chat is deleted, not while it may just be
    /// unarchived, its update arriving before or after either answer.
    #[test]
    fn a_shared_worktree_opens_only_for_a_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dunce::canonicalize(dir.path()).unwrap();
        let worktree = worktree.to_str().unwrap();
        let in_worktree = |id: &str| {
            let mut thread = archived(id);
            thread["worktreePath"] = json!(worktree);
            thread
        };
        let open = |world: &World| {
            Sandbox::of_world(world, |_| true, |t| t.as_str() == "t-shared")
                .resolve(worktree)
                .is_some()
        };
        let assert_kept = |world: &World, at: Location| {
            assert_eq!(world.thread("t-private").unwrap().location, at);
            assert!(!open(world));
            assert_eq!(world.known_since("t-private"), Some(10));
        };
        // Up to the titles request; `archived_before` the refresh, which another chat's removal
        // then starts, or leaving the stream itself.
        let missing = |archived_before: bool| {
            let mut snapshot = world_snapshot();
            snapshot["threads"] = json!([in_worktree("t-shared"), archived("t-other-chat")]);
            let private = in_worktree("t-private");
            let (mut feed, mut world) = if archived_before {
                synced_with(snapshot, &[private])
            } else {
                snapshot["threads"].as_array_mut().unwrap().push(private);
                synced_with(snapshot, &[])
            };
            let (left, archive) = if archived_before {
                ("t-other-chat", vec![archived("t-other-chat")])
            } else {
                ("t-private", vec![])
            };
            let out = feed.on_frame(&mut world, &removal(11, left)).unwrap();
            assert_eq!(asks(&out), archive_request(2));
            assert_kept(&world, Location::Archive);
            let out = feed
                .on_frame(&mut world, &archived_answer(2, &archive))
                .unwrap();
            assert!(out.changed && feed.synced(), "published");
            assert_kept(&world, Location::Archive);
            assert_eq!(asks(&out), titles_request(3, "t-private"));
            (feed, world)
        };
        for archived_before in [true, false] {
            let exists = titles_answer(3, json!({"t-private": "Chat"}));
            let unarchived = update(12, in_worktree("t-private"));

            let (mut feed, mut world) = missing(archived_before);
            let out = feed.on_frame(&mut world, &exists).unwrap();
            assert_eq!(asks(&out), None);
            assert_kept(&world, Location::Archive);
            feed.on_frame(&mut world, &unarchived).unwrap();
            assert_kept(&world, Location::Active);

            // Without a title: deleted after that update, its removal still on its way.
            for titles in [exists, titles_answer(3, json!({}))] {
                let (mut feed, mut world) = missing(archived_before);
                feed.on_frame(&mut world, &unarchived).unwrap();
                feed.on_frame(&mut world, &titles).unwrap();
                assert_kept(&world, Location::Active);
            }

            let (mut feed, mut world) = missing(archived_before);
            let out = feed
                .on_frame(&mut world, &titles_answer(3, json!({})))
                .unwrap();
            assert!(out.changed && open(&world));
            assert!(world.thread("t-private").is_none());
            assert_eq!(world.known_since("t-private"), None);
        }
    }

    #[test]
    fn an_active_update_supersedes_a_pending_removal() {
        let (mut feed, mut world) = synced();
        feed.on_frame(&mut world, &removal(11, "t-shared")).unwrap();
        feed.on_frame(&mut world, &update(12, archived("t-shared")))
            .unwrap();
        feed.on_frame(&mut world, &archived_answer(2, &[archived("t-shared")]))
            .unwrap();
        assert_eq!(world.thread("t-shared").unwrap().location, Location::Active);
        assert_eq!(world.known_since("t-shared"), Some(10));
    }

    /// The archive is read after the shell snapshot, so a chat archived in between is in it.
    #[test]
    fn the_archive_is_read_after_the_shell_snapshot() {
        let requests: Vec<Value> = Feed::requests()
            .iter()
            .map(|r| serde_json::from_str(r).unwrap())
            .collect();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["tag"], "orchestration.subscribeShell");
        assert_eq!(requests[0]["payload"], json!({}));
        assert_eq!(requests[1]["tag"], "subscribeDiscoveredLocalServers");

        let (mut feed, mut world) = (Feed::new(), World::default());
        let enrichment = json!({"kind": "snapshot", "resolvedRepositoryIdentityRoots": [],
            "snapshot": {"projects": [], "threads": [], "archivedThreads": []}});
        let out = feed
            .on_frame(&mut world, &chunk(SHELL, json!([enrichment])))
            .unwrap();
        assert_eq!(asks(&out), None);
        let out = feed
            .on_frame(
                &mut world,
                &chunk(SHELL, json!([snapshot_item(world_snapshot())])),
            )
            .unwrap();
        assert_eq!(asks(&out), archive_request(1));
        let out = feed
            .on_frame(
                &mut world,
                &chunk(SHELL, json!([snapshot_item(world_snapshot())])),
            )
            .unwrap();
        assert_eq!(asks(&out), None, "once");
    }

    #[test]
    fn mirrors_and_acknowledges_every_chunk() {
        let (mut feed, mut world) = (Feed::new(), World::default());
        let out = feed
            .on_frame(&mut world, &chunk(SERVERS, json!([servers_list()])))
            .unwrap();
        assert!(out.changed && !feed.synced());
        assert_eq!(
            out.upstream,
            [frame::ack(&RequestId::Text(SERVERS.into())).to_string()]
        );
        assert_eq!(world.local_servers().len(), 3);

        feed.on_frame(
            &mut world,
            &chunk(SHELL, json!([snapshot_item(world_snapshot())])),
        )
        .unwrap();
        assert!(
            !feed.synced() && world.thread("t-sub").is_some(),
            "archived chats pending"
        );
        let out = feed
            .on_frame(&mut world, &archived_answer(1, &[archived("t-old")]))
            .unwrap();
        assert!(out.changed && feed.synced());
        assert_eq!(world.thread("t-old").unwrap().location, Location::Archive);

        let pong = feed.on_frame(&mut world, r#"{"_tag":"Pong"}"#).unwrap();
        assert_eq!(pong, FeedOutput::default());
    }

    #[test]
    fn failed_refreshes_restart_the_feed() {
        let asked = || {
            let (mut feed, mut world) = synced();
            feed.on_frame(&mut world, &removal(11, "t-ro")).unwrap();
            (feed, world)
        };
        let (mut feed, mut world) = asked();
        assert_eq!(
            feed.on_frame(&mut world, &refusal("coop-archived-2")),
            Err(FeedError::Ended)
        );
        let malformed = FeedError::Mirror(MirrorError::Malformed("thread titles"));
        for (titles, error) in [
            (refusal("coop-titles-3"), FeedError::Ended),
            (titles_answer(3, json!(null)), malformed),
        ] {
            let (mut feed, mut world) = asked();
            let out = feed.on_frame(&mut world, &archived_answer(2, &[])).unwrap();
            assert_eq!(asks(&out), titles_request(3, "t-ro"));
            assert_eq!(feed.on_frame(&mut world, &titles), Err(error));
            assert!(world.thread("t-ro").is_some());
        }
    }

    #[test]
    fn endings_and_garbage_restart_the_feed() {
        let (mut feed, mut world) = (Feed::new(), World::default());
        let exit =
            json!({"_tag": "Exit", "requestId": SHELL, "exit": {"_tag": "Success", "value": null}});
        assert_eq!(
            feed.on_frame(&mut world, &exit.to_string()),
            Err(FeedError::Ended)
        );
        let refused = refusal("coop-archived-1");
        assert_eq!(feed.on_frame(&mut world, &refused), Err(FeedError::Ended));
        assert_eq!(feed.on_frame(&mut world, "nope"), Err(FeedError::Malformed));
        assert_eq!(
            feed.on_frame(&mut world, &chunk("other", json!([]))),
            Err(FeedError::Malformed)
        );
        assert!(matches!(
            feed.on_frame(&mut world, &chunk(SHELL, json!([{"kind": "mystery"}]))),
            Err(FeedError::Mirror(_))
        ));
    }
}
