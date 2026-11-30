//! Sessions against the real host proxy: a live session grants its members what it
//! shares, joined with their forever share, and stopping it takes back at once what it alone
//! gave: sockets resync, answers in flight and tunnels are cut, offers shrink.

use super::*;

/// `projects`, every chat of each, with their dev servers.
fn listing<const N: usize>(projects: [(&str, ProjectAccess); N]) -> Share {
    Share {
        projects: projects
            .into_iter()
            .map(|(id, access)| {
                let share = ProjectShare {
                    access,
                    chats: ChatScope::All,
                };
                (id.to_owned(), share)
            })
            .collect(),
        share_dev_servers: true,
        ..Share::default()
    }
}

impl Env {
    /// A live session of Pau's sharing `share`, that `friends` joined.
    async fn start_session(&self, friends: &[&Node], share: Share) -> String {
        let id = self
            .pau
            .create_session("Jam", BTreeSet::new(), share, true)
            .await
            .unwrap();
        for friend in friends {
            common::join(&self.pau, friend, &id).await;
        }
        id
    }

    /// The projects and chats Max's T3 Code is shown on a fresh socket.
    async fn shown(&self) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut rpc = self.client.socket().await;
        let (_, snapshot) = rpc.subscribe_shell().await;
        (ids(&snapshot["projects"]), ids(&snapshot["threads"]))
    }

    async fn permissions(&self) -> Value {
        let session: Value =
            serde_json::from_str(&self.client.get("/api/auth/session").await.1).unwrap();
        session["permissions"].clone()
    }
}

/// Reads `recv` until it fails; how much came before. Panics if it ends as if complete.
async fn read_until_cut(mut recv: RecvStream) -> usize {
    let mut read = 0;
    loop {
        let chunk = tokio::time::timeout(WAIT, recv.read_chunk(1 << 16))
            .await
            .expect("a chunk in time");
        match chunk {
            Ok(Some(chunk)) => read += chunk.len(),
            Ok(None) => panic!("finished as if complete"),
            Err(_) => return read,
        }
    }
}

#[tokio::test]
async fn a_live_session_grants_its_members_and_stopping_it_takes_everything_back() {
    let env = Env::new(SharePolicy::default()).await;
    let ada = common::node("Ada").await;
    befriend(&env.pau, &ada).await;

    // Ada's session is nothing of Max's.
    env.start_session(&[&ada], listing([("p-shared", everything())]))
        .await;
    assert_eq!(env.shown().await, (set(&[]), set(&[])));
    assert!(env.advertised().is_empty());
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));

    let mut rpc = env.client.socket().await;
    rpc.subscribe_shell().await;
    let jam = env
        .start_session(&[&env.max], listing([("p-shared", preset(Preset::Reply))]))
        .await;
    assert_eq!(rpc.closed().await, 1012, "a session starting resyncs");
    let mut rpc = env.client.socket().await;
    let (_, snapshot) = rpc.subscribe_shell().await;
    assert_eq!(ids(&snapshot["projects"]), set(&["p-shared"]));
    assert!(ids(&snapshot["threads"]).contains("t-shared"));
    until("its dev server is offered", || async {
        (env.advertised() == BTreeSet::from([env.shared.port])).then_some(())
    })
    .await;
    let local = env
        .max
        .open_tunnel(&env.pau.id(), env.shared.port)
        .await
        .unwrap();
    let mut tunnel = TcpStream::connect(("127.0.0.1", local)).await.unwrap();
    tunnel.write_all(b"ping").await.unwrap();
    let mut heard = [0; 4];
    tunnel.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");
    let (status, _, transcript) = env
        .raw_get("/api/orchestration/threads/t-second/transcript", "client")
        .await;
    assert_eq!(status, 200);
    let transcript = tokio::spawn(read_until_cut(transcript));
    tokio::time::sleep(Duration::from_millis(200)).await;

    env.pau.stop_session(&jam).unwrap();
    assert_eq!(rpc.closed().await, 1012);
    assert!(transcript.await.unwrap() > 0, "the answer in flight is cut");
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(WAIT, tunnel.read_to_end(&mut rest)).await;
    assert!(closed.is_ok() && rest.is_empty(), "the open tunnel is cut");
    assert!(matches!(
        env.ask_tunnel(env.shared.port).await,
        TunnelResponse::Denied { .. }
    ));
    assert_eq!(
        env.raw("/api/orchestration/threads/t-shared/transcript", "client")
            .await
            .0,
        404
    );
    until("nothing offered", || async {
        let remote = env.max.friend(&env.pau.id())?.remote?;
        (remote.projects.is_empty() && remote.ports.is_empty()).then_some(())
    })
    .await;
    assert_eq!(env.shown().await, (set(&[]), set(&[])));
    assert!(
        env.pau
            .sessions()
            .iter()
            .any(|s| s.id == jam && s.live_since.is_none())
    );
}

#[tokio::test]
async fn a_session_adds_to_the_forever_share_and_lifts_no_cap_of_it() {
    // Forever: `p-shared` with files, under the approval cap. Session: `p-other` in full.
    let mut forever = share_with(
        ProjectAccess {
            files: true,
            ..preset(Preset::Reply)
        },
        ChatScope::All,
    );
    forever.share.require_approval = true;
    let env = Env::new(forever).await;
    let permissions = env.permissions().await;
    assert!(
        !permissions
            .as_array()
            .unwrap()
            .contains(&json!("filesystem:write"))
    );

    env.start_session(&[&env.max], listing([("p-other", everything())]))
        .await;
    until("the session's files are granted", || async {
        let permissions = env.permissions().await;
        permissions
            .as_array()
            .unwrap()
            .contains(&json!("filesystem:write"))
            .then_some(())
    })
    .await;
    assert_eq!(env.shown().await.0, set(&["p-shared", "p-other"]));
    let mut rpc = env.client.socket().await;
    let write =
        |cwd: &str| json!({"cwd": env.path(cwd), "relativePath": "new.txt", "contents": "x"});
    let written = rpc.call("projects.writeFile", write("other")).await;
    assert!(success(&written), "{written}");
    let held = rpc.call("projects.writeFile", write("shared")).await;
    assert!(denied(&held), "the forever share's cap holds there: {held}");
    let calls = env.mock.state.calls("projects.writeFile");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["cwd"], env.path("other"));
}

#[tokio::test]
async fn every_project_covers_later_ones_and_chats_started_there_stay_theirs() {
    let env = Env::new(SharePolicy::default()).await;
    let everything_new = Share {
        all_projects: Some(preset(Preset::ReplyAndNewChats)),
        ..Share::default()
    };
    let jam = env.start_session(&[&env.max], everything_new).await;
    until("every project shown", || async {
        (env.shown().await.0 == set(&["p-shared", "p-other"])).then_some(())
    })
    .await;

    std::fs::create_dir_all(env.path("later")).unwrap();
    env.mock.state.add_project("p-later", "later", "t-later");
    until("the project made later shown", || async {
        (env.shown().await.0 == set(&["p-shared", "p-other", "p-later"])).then_some(())
    })
    .await;
    let mut rpc = env.client.socket().await;
    let (shell, _) = rpc.subscribe_shell().await;
    let create = json!({"type": "thread.create", "commandId": "create", "threadId": "t-mine",
        "projectId": "p-later", "title": "New", "modelSelection": {}, "runtimeMode": "full-access",
        "interactionMode": "default", "branch": null, "worktreePath": null});
    let created = rpc.call("orchestration.dispatchCommand", create).await;
    assert!(success(&created), "{created}");
    assert_eq!(env.created_threads("p-later"), set(&["t-mine"]));
    let delta = rpc.next(shell, "Chunk").await;
    assert_eq!(delta["values"][0]["thread"]["id"], "t-mine");
    let probe = rpc.call("server.probe", json!({})).await;
    assert!(success(&probe), "recording it cut nothing: {probe}");

    // The session over, a forever share of that project with no chats selected shows theirs.
    env.pau.stop_session(&jam).unwrap();
    env.set_share(SharePolicy {
        paused: false,
        share: Share {
            projects: BTreeMap::from([(
                "p-later".to_owned(),
                ProjectShare {
                    access: preset(Preset::Reply),
                    chats: ChatScope::Selected(BTreeSet::new()),
                },
            )]),
            ..Share::default()
        },
    });
    until("only their own chat there", || async {
        (env.shown().await == (set(&["p-later"]), set(&["t-mine"]))).then_some(())
    })
    .await;
}
