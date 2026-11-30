//! Two full app backends, each on its own data dir, driven through the same IPC the UI uses.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use coop_core::store;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{
    INVOKE_KEY, MockRuntime, get_ipc_response, mock_builder, mock_context, noop_assets,
};
use tauri::webview::InvokeRequest;
use tauri::{App, Listener, Manager, WebviewWindow, WebviewWindowBuilder};
use tempfile::TempDir;

use crate::backend::{Backend, STATE_CHANGED};
use crate::commands;

struct Instance {
    app: App<MockRuntime>,
    webview: WebviewWindow<MockRuntime>,
    events: Arc<AtomicUsize>,
    /// The state the last `state-changed` carried.
    last_event: Arc<Mutex<Value>>,
}

impl Instance {
    fn new(data_dir: &Path) -> Self {
        let app = mock_builder()
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))
            .plugin(tauri_plugin_notification::init())
            .manage(Backend::new(Some(data_dir.to_owned())))
            .invoke_handler(commands::handler())
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = WebviewWindowBuilder::new(&app, "panel", Default::default())
            .build()
            .unwrap();
        let events = Arc::new(AtomicUsize::new(0));
        let last_event = Arc::new(Mutex::new(Value::Null));
        let (counter, last) = (events.clone(), last_event.clone());
        app.listen(STATE_CHANGED, move |event| {
            counter.fetch_add(1, Ordering::Relaxed);
            *last.lock().unwrap() = serde_json::from_str(event.payload()).unwrap();
        });
        // As if the panel showed: only then does the UI hear about changes.
        app.state::<Backend>().set_panel_visible(app.handle(), true);
        Self {
            app,
            webview,
            events,
            last_event,
        }
    }

    fn call<T: DeserializeOwned>(&self, cmd: &str, args: Value) -> Result<T, String> {
        let request = InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        };
        match get_ipc_response(&self.webview, request) {
            Ok(body) => Ok(body.deserialize().unwrap()),
            Err(Value::String(message)) => Err(message),
            Err(other) => panic!("{cmd} failed without a message: {other}"),
        }
    }

    fn state(&self) -> Value {
        self.call("get_state", json!({})).unwrap()
    }

    /// Polls `get_state` until `done` holds for it.
    fn wait_for(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let state = self.state();
            if done(&state) {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {state:#}"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn shutdown(&self) {
        tauri::async_runtime::block_on(self.app.state::<Backend>().shutdown());
    }
}

/// Points T3 Code's home at an empty dir, once per process, keeping the user's real T3 Code out
/// of the tests.
fn without_t3() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = TempDir::new().unwrap();
        // SAFETY: set before any test starts a node, the only readers.
        unsafe { std::env::set_var("T3CODE_HOME", home.path()) };
        home
    });
}

/// The object's field names, as `types.ts` spells them.
fn keys(object: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = object
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

fn online_with_path(state: &Value) -> bool {
    state["friends"][0]["link"]["path"]["kind"].is_string()
}

/// The first friend's sessions I am in, as (id, name, live).
fn their_sessions(state: &Value) -> Vec<(String, String, bool)> {
    let sessions = state["friends"][0]["theirSessions"].as_array().cloned();
    sessions
        .unwrap_or_default()
        .iter()
        .map(|s| {
            let text = |key: &str| s[key].as_str().unwrap_or_default().to_owned();
            (text("id"), text("name"), s["live"] == true)
        })
        .collect()
}

/// Says "ping" through `localhost:port` and expects it back.
fn echoes(port: u16) -> bool {
    let Ok(mut conn) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let mut echoed = [0; 4];
    conn.write_all(b"ping").is_ok() && conn.read_exact(&mut echoed).is_ok() && &echoed == b"ping"
}

#[test]
fn sessions_are_checked_kept_and_listed() {
    without_t3();
    let dir = TempDir::new().unwrap();
    let a = Instance::new(dir.path());
    let fresh = a.state();
    assert_eq!(
        keys(&fresh),
        [
            "displayName",
            "friends",
            "id",
            "invites",
            "joining",
            "knocks",
            "sessionInvites",
            "sessions",
            "settings",
            "t3"
        ]
    );
    assert_eq!(
        (&fresh["sessions"], &fresh["knocks"], &fresh["joining"]),
        (&json!([]), &json!([]), &Value::Null)
    );

    let stranger = coop_core::SecretKey::generate().public().to_string();
    let share = json!({
        "allProjects": { "preset": "reply" },
        "projects": {},
        "requireApproval": false,
        "terminal": "off",
        "shareDevServers": true,
        "extraPorts": [9000],
        "excludedPorts": [],
    });
    let create = |name: &str, invite: Value, start: bool| {
        a.call::<String>(
            "create_session",
            json!({ "name": name, "invite": invite, "share": share, "start": start }),
        )
    };
    // Core's refusals, in the UI's words.
    assert_eq!(
        create("  ", json!([]), false).unwrap_err(),
        "Give the session a name of up to 64 characters"
    );
    let gone = "That friend is no longer in your list";
    assert_eq!(create("Jam", json!([stranger]), false).unwrap_err(), gone);
    assert_eq!(create("Jam", json!(["nobody"]), false).unwrap_err(), gone);

    let jam = create(" Jam ", json!([]), false).unwrap();
    let state = a.state();
    let session = &state["sessions"][0];
    assert_eq!(
        keys(session),
        [
            "code",
            "codeStatus",
            "devServers",
            "friends",
            "id",
            "invited",
            "link",
            "liveSince",
            "name",
            "ready",
            "share"
        ]
    );
    let code = session["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 9);
    assert!(
        session["link"]
            .as_str()
            .unwrap()
            .starts_with("coop-for-t3code://join/")
    );
    assert_eq!(
        session["codeStatus"],
        Value::Null,
        "not published while ended"
    );
    assert_eq!(
        (&session["id"], &session["name"], &session["liveSince"]),
        (&json!(jam), &json!("Jam"), &Value::Null)
    );
    assert_eq!(
        keys(&session["share"]),
        [
            "allProjects",
            "excludedPorts",
            "extraPorts",
            "projects",
            "requireApproval",
            "shareDevServers",
            "terminal"
        ]
    );
    assert_eq!(
        session["share"]["allProjects"],
        json!({ "preset": "reply", "organize": "off", "files": false, "git": "off" }),
        "left out capabilities are off"
    );
    assert_eq!(session["devServers"], json!([]));

    let unknown = "That session is gone";
    assert_eq!(
        a.call::<()>("start_session", json!({ "sessionId": "nope" }))
            .unwrap_err(),
        unknown
    );

    a.call::<()>("start_session", json!({ "sessionId": jam }))
        .unwrap();
    let live = &a.state()["sessions"][0];
    assert!(live["liveSince"].is_i64());
    assert!(live["codeStatus"].is_string(), "published while live");
    // My own session's code, in either form, is no code for me to enter.
    for own in [&live["code"], &live["link"]] {
        assert_eq!(
            a.call::<Value>("enter_code", json!({ "code": own })),
            Err("That's your own session's code. Send it to whoever should join.".into())
        );
    }
    a.call::<()>("new_session_code", json!({ "sessionId": jam }))
        .unwrap();
    assert_ne!(a.state()["sessions"][0]["code"], json!(code));
    assert_eq!(
        a.call::<()>("new_session_code", json!({ "sessionId": "nope" }))
            .unwrap_err(),
        unknown
    );
    a.call::<()>("stop_session", json!({ "sessionId": jam }))
        .unwrap();
    a.call::<()>(
        "update_session",
        json!({ "sessionId": jam, "name": "Ace", "share": share }),
    )
    .unwrap();
    assert_eq!(
        (
            &a.state()["sessions"][0]["name"],
            &a.state()["sessions"][0]["liveSince"]
        ),
        (&json!("Ace"), &Value::Null)
    );

    // The panel hears about it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while a.last_event.lock().unwrap()["sessions"][0]["name"] != "Ace" {
        assert!(Instant::now() < deadline, "no state-changed for the edit");
        std::thread::sleep(Duration::from_millis(50));
    }

    a.call::<()>("delete_session", json!({ "sessionId": jam }))
        .unwrap();
    assert_eq!(a.state()["sessions"], json!([]));

    // Friends only.
    assert_eq!(
        a.call::<()>(
            "set_show_in_t3",
            json!({ "friendId": stranger, "on": false })
        )
        .unwrap_err(),
        gone
    );
    assert_eq!(
        a.call::<()>("knock", json!({ "friendId": stranger, "text": "" }))
            .unwrap_err(),
        gone
    );
    // Requests that are gone: accepting one says so, the rest is no error.
    assert_eq!(
        a.call::<()>("accept_knock", json!({ "id": "nope" }))
            .unwrap_err(),
        "That request is gone"
    );
    a.call::<()>("dismiss_knock", json!({ "id": "nope" }))
        .unwrap();
    a.call::<()>("cancel_join", json!({})).unwrap();
    a.shutdown();
}

#[test]
#[ignore = "needs the network: the two nodes find each other through n0 discovery"]
fn two_instances_befriend_share_and_remove() {
    without_t3();
    let (dir_a, dir_b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (a, b) = (Instance::new(dir_a.path()), Instance::new(dir_b.path()));

    let fresh = a.wait_for("T3 Code found missing", |state| {
        state["t3"] == json!({ "status": "notInstalled" })
    });
    assert_eq!(fresh["displayName"], Value::Null);
    assert_eq!(fresh["settings"]["notifyDevServers"], true, "on by default");
    // No notifications from tests.
    for instance in [&a, &b] {
        instance
            .call::<()>("set_notify_dev_servers", json!({ "on": false }))
            .unwrap();
    }
    assert_eq!(a.state()["settings"]["notifyDevServers"], false);
    assert_eq!(
        fresh["settings"]["startAtLogin"],
        Value::Null,
        "not offered on its own data dir"
    );
    assert_eq!(
        a.call::<()>("set_start_at_login", json!({ "on": true })),
        Err("Start at login isn't available for this instance".into())
    );
    assert_eq!(
        a.call::<()>("set_display_name", json!({ "name": "  " })),
        Err("Pick a name your friends will recognise".into())
    );
    a.call::<()>("set_display_name", json!({ "name": " Ada " }))
        .unwrap();
    b.call::<()>("set_display_name", json!({ "name": "Bob" }))
        .unwrap();
    assert_eq!(a.state()["displayName"], "Ada");

    // Paired by short code, found through n0 discovery: the code leads to the full invite.
    let created = Instant::now();
    let invite: Value = a.call("create_invite", json!({})).unwrap();
    let (link, short_code) = (
        invite["code"].as_str().unwrap(),
        invite["shortCode"].as_str().unwrap(),
    );
    assert!(link.starts_with("coop-for-t3code://invite/"));
    assert_eq!(a.state()["invites"][0]["id"], invite["id"]);
    for own in [link, short_code] {
        assert_eq!(
            a.call::<Value>("enter_code", json!({ "code": own })),
            Err("That's your own invite. Send it to a friend instead.".into())
        );
    }
    assert_eq!(
        b.call::<Value>("enter_code", json!({ "code": "hello" })),
        Err(
            "That isn't an invite or a session's code. Codes look like K7QM-2XPD; links start with coop-for-t3code://."
                .into()
        )
    );
    a.wait_for("the short code published", |state| {
        state["invites"][0]["shortCode"]["status"] == "ready"
    });
    println!("short code ready {:?} after creating it", created.elapsed());
    let typed = short_code.to_lowercase().replace('-', " ");
    let accepting = Instant::now();
    b.call::<()>("enter_code", json!({ "code": typed }))
        .unwrap();
    println!("asked by short code in {:?}", accepting.elapsed());
    let asked = &b.state()["joining"];
    assert_eq!(
        (&asked["hostName"], &asked["sessionName"], &asked["status"]),
        (&json!("Ada"), &Value::Null, &json!("waiting"))
    );
    let asking = a.wait_for("Bob's request", |state| state["knocks"][0].is_object());
    let knock = &asking["knocks"][0];
    assert_eq!(
        (&knock["friendId"], &knock["sessionId"], &knock["name"]),
        (&Value::Null, &Value::Null, &json!("Bob"))
    );
    assert_eq!(knock["check"], asked["check"], "both see the same digits");
    assert_eq!(a.state()["friends"], json!([]), "nobody added yet");
    a.call::<()>("accept_knock", json!({ "id": knock["id"] }))
        .unwrap();

    let a_state = a.wait_for("Bob online with a path", online_with_path);
    let b_state = b.wait_for("Ada online with a path", online_with_path);
    assert_eq!(b_state["joining"]["status"], "accepted");
    let ada_id = b_state["friends"][0]["id"].as_str().unwrap();
    b.call::<()>("cancel_join", json!({})).unwrap();
    println!("A sees {:#}", a_state["friends"][0]["link"]);
    println!("B sees {:#}", b_state["friends"][0]["link"]);
    let bob = &a_state["friends"][0];
    assert_eq!(a_state["invites"][0]["redeemedBy"], bob["id"]);
    assert_eq!(bob["name"], "Bob");
    assert_eq!(bob["inT3Code"], false);
    assert_eq!(bob["agentLink"], json!({ "state": "notLinked" }));
    let bob_id = bob["id"].as_str().unwrap();

    // While the panel shows, RTT changes reach the UI at most about once a second.
    let before = a.events.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(5));
    let idle_events = a.events.load(Ordering::Relaxed) - before;
    println!("state-changed events in 5 s while idle: {idle_events}");
    assert!(idle_events <= 6, "{idle_events} events in 5 s");
    assert_eq!(
        a.last_event.lock().unwrap()["friends"][0]["name"],
        "Bob",
        "events carry the state"
    );

    // A dev server on A, shared by hand.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let dev_port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut conn in server.incoming().flatten() {
            let mut buf = [0; 4];
            if conn.read_exact(&mut buf).is_ok() {
                let _ = conn.write_all(&buf);
            }
        }
    });

    // Threads Bob created are his, not the policy's: edits keep them.
    let node =
        tauri::async_runtime::block_on(a.app.state::<Backend>().node(a.app.handle())).unwrap();
    let bob_key: coop_core::EndpointId = bob_id.parse().unwrap();
    let policy = json!({
        "paused": false,
        "allProjects": null,
        "projects": { "p1": { "preset": "reply", "chats": { "type": "selected", "threadIds": ["t1"] } } },
        "requireApproval": true,
        "terminal": "view",
        "shareDevServers": true,
        "extraPorts": [dev_port],
        "excludedPorts": [],
    });
    a.call::<()>(
        "set_share_policy",
        json!({ "friendId": bob_id, "policy": policy }),
    )
    .unwrap();
    node.store()
        .update(|state| {
            let bob = state.friends.get_mut(&bob_key).unwrap();
            bob.created_threads
                .insert("p1".into(), [store::ThreadId::new("t9")].into());
        })
        .unwrap();
    // Capabilities the UI leaves out are off; it gets them back explicitly.
    let shared_p1 = &a.state()["friends"][0]["share"]["projects"]["p1"];
    assert_eq!(
        (
            &shared_p1["organize"],
            &shared_p1["files"],
            &shared_p1["git"]
        ),
        (&json!("off"), &json!(false), &json!("off"))
    );
    let mut edited = policy.clone();
    edited["projects"]["p1"] = json!({ "preset": "replyAndNewChats", "organize": "tidyAndDelete",
        "files": true, "git": "localAndPush", "chats": { "type": "selected", "threadIds": ["t1"] } });
    a.call::<()>(
        "set_share_policy",
        json!({ "friendId": bob_id, "policy": edited }),
    )
    .unwrap();
    assert_eq!(a.state()["friends"][0]["share"], edited);
    assert_eq!(
        a.state()["friends"][0]["devServers"],
        json!([]),
        "no T3 Code, so no dev servers running"
    );
    let kept = node
        .store()
        .read(|state| state.friends[&bob_key].created_threads["p1"].clone());
    assert_eq!(kept, [store::ThreadId::new("t9")].into());

    // Nothing listens on B until the port is opened.
    let shared = b.wait_for("Ada's dev server", |state| {
        state["friends"][0]["sharedPorts"][0]["remotePort"] == dev_port
    });
    assert_eq!(
        shared["friends"][0]["sharedPorts"][0]["localPort"],
        Value::Null
    );
    assert_eq!(shared["friends"][0]["autoOpenPorts"], false);
    assert_eq!(
        b.call::<()>("open_port", json!({ "friendId": ada_id, "remotePort": 1 })),
        Err("Ada stopped sharing :1".into())
    );

    // Opened automatically once that is on; on one machine its port is taken, so B's end differs.
    b.call::<()>("set_auto_open", json!({ "friendId": ada_id, "on": true }))
        .unwrap();
    let opened = |state: &Value| state["friends"][0]["sharedPorts"][0]["localPort"].is_u64();
    let state = b.wait_for("Ada's port opened automatically", opened);
    assert_eq!(state["friends"][0]["autoOpenPorts"], true);
    let local = state["friends"][0]["sharedPorts"][0]["localPort"]
        .as_u64()
        .unwrap() as u16;
    assert_ne!(local, dev_port);
    assert!(echoes(local));
    assert_eq!(
        state["friends"][0]["sharedPorts"][0]["urls"],
        json!([
            format!("http://ada.localhost:{local}"),
            format!("http://localhost:{local}")
        ])
    );
    println!("auto-open: B localhost:{local} -> A localhost:{dev_port} echoed");

    // Closed: nothing listens on B, and it stays closed until opened by hand.
    b.call::<()>(
        "close_port",
        json!({ "friendId": ada_id, "remotePort": dev_port }),
    )
    .unwrap();
    assert!(!opened(&b.state()));
    assert!(!echoes(local));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!opened(&b.state()), "not reopened automatically");
    // By hand, as `open_port` does before it opens the browser (none in tests).
    let b_node =
        tauri::async_runtime::block_on(b.app.state::<Backend>().node(b.app.handle())).unwrap();
    let local =
        tauri::async_runtime::block_on(b_node.open_tunnel(&ada_id.parse().unwrap(), dev_port))
            .unwrap();
    assert_eq!(
        b.state()["friends"][0]["sharedPorts"][0]["localPort"],
        local
    );
    assert!(echoes(local));
    println!("tunnel: B localhost:{local} -> A localhost:{dev_port} echoed");

    // A relay change restarts the node, which then reconnects.
    assert_eq!(
        a.call::<()>("set_relay_url", json!({ "url": "relay.example.com" })),
        Err("Relay URL must look like https://relay.example.com".into())
    );
    a.call::<()>(
        "set_relay_url",
        json!({ "url": "https://relay.example.com" }),
    )
    .unwrap();
    assert_eq!(
        a.state()["settings"]["relayUrl"],
        "https://relay.example.com/"
    );
    a.call::<()>("set_relay_url", json!({ "url": null }))
        .unwrap();
    assert_eq!(a.state()["settings"]["relayUrl"], Value::Null);
    a.wait_for("Bob back online after the restarts", online_with_path);
    // B's tunnel closed while Ada was gone and opens again by itself.
    let state = b.wait_for("Ada's port reopened after the reconnect", |state| {
        opened(state)
            && echoes(
                state["friends"][0]["sharedPorts"][0]["localPort"]
                    .as_u64()
                    .unwrap() as u16,
            )
    });
    println!(
        "auto-open after reconnect: B localhost:{}",
        state["friends"][0]["sharedPorts"][0]["localPort"]
    );

    // Not in T3 Code, so asking to link again changes nothing.
    a.call::<()>("relink_agents", json!({ "friendId": bob_id }))
        .unwrap();
    assert_eq!(
        a.state()["friends"][0]["agentLink"],
        json!({ "state": "notLinked" })
    );

    // A session Bob is invited to and joins, which he then sees, asks to start again, and is
    // in once it is live.
    let jam: String = a
        .call(
            "create_session",
            json!({ "name": "Jam", "invite": [bob_id], "share": edited, "start": false }),
        )
        .unwrap();
    let session = &a.state()["sessions"][0];
    assert_eq!(
        (&session["friends"], &session["invited"]),
        (&json!([]), &json!([bob_id]))
    );
    let bob_state = &a.state()["friends"][0];
    assert_eq!(
        (&bob_state["showInT3"], &bob_state["hidesMine"]),
        (&json!(true), &json!(false))
    );
    let invited = b.wait_for("Ada's invite", |state| {
        state["sessionInvites"]
            .as_array()
            .is_some_and(|i| !i.is_empty())
    });
    assert_eq!(
        invited["sessionInvites"],
        json!([{ "friendId": ada_id, "sessionId": jam, "sessionName": "Jam", "live": false }])
    );
    assert_eq!(invited["friends"][0]["theirSessions"], json!([]));
    b.call::<()>(
        "accept_session_invite",
        json!({ "friendId": ada_id, "sessionId": jam }),
    )
    .unwrap();
    let their_jam = |live: bool| vec![(jam.clone(), "Jam".to_owned(), live)];
    let joined = b.wait_for("Ada's session", |state| {
        their_sessions(state) == their_jam(false)
    });
    assert_eq!(joined["sessionInvites"], json!([]));
    assert_eq!(a.state()["sessions"][0]["friends"], json!([bob_id]));
    assert_eq!(
        b.call::<()>(
            "decline_session_invite",
            json!({ "friendId": ada_id, "sessionId": jam }),
        ),
        Err("That session is gone".into()),
        "no invite left"
    );

    // Bob switches Ada off on his side: her ports leave, her sessions stay, Ada hears.
    b.call::<()>("set_show_in_t3", json!({ "friendId": ada_id, "on": false }))
        .unwrap();
    let hidden = b.wait_for("Ada's ports gone while hidden", |state| {
        state["friends"][0]["sharedPorts"] == json!([])
    });
    assert_eq!(hidden["friends"][0]["showInT3"], false);
    assert_eq!(their_sessions(&hidden), their_jam(false));
    a.wait_for("Bob hiding what Ada shares", |state| {
        state["friends"][0]["hidesMine"] == true
    });

    assert_eq!(
        b.call::<()>(
            "knock",
            json!({ "friendId": ada_id, "sessionId": "nope", "text": "" })
        ),
        Err("That session is gone".into())
    );
    // Knocking shows Ada again.
    b.call::<()>(
        "knock",
        json!({ "friendId": ada_id, "sessionId": jam, "text": " Can we keep going? " }),
    )
    .unwrap();
    assert_eq!(b.state()["friends"][0]["showInT3"], true);
    let knocked = a.wait_for("Bob's knock", |state| state["knocks"][0].is_object());
    let knock = &knocked["knocks"][0];
    assert_eq!(
        keys(knock),
        ["at", "check", "friendId", "id", "name", "sessionId", "text"]
    );
    assert_eq!(
        (&knock["friendId"], &knock["sessionId"], &knock["text"]),
        (&json!(bob_id), &json!(jam), &json!("Can we keep going?"))
    );
    assert_eq!(
        (&knock["name"], &knock["check"]),
        (&json!("Bob"), &Value::Null)
    );
    assert!(knock["at"].is_i64() && knock["id"].is_string());
    a.wait_for("Bob showing what Ada shares again", |state| {
        state["friends"][0]["hidesMine"] == false
    });
    a.call::<()>("dismiss_knock", json!({ "id": knock["id"] }))
        .unwrap();
    assert_eq!(a.state()["knocks"], json!([]));
    b.call::<()>("knock", json!({ "friendId": ada_id, "text": "" }))
        .unwrap();
    a.wait_for("Bob's knock for access in general", |state| {
        state["knocks"][0]["sessionId"] == Value::Null
    });
    // Starting a session he is in answers it.
    a.call::<()>("start_session", json!({ "sessionId": jam }))
        .unwrap();
    assert_eq!(a.state()["knocks"], json!([]));
    b.wait_for("Ada's session live", |state| {
        their_sessions(state) == their_jam(true)
    });
    a.call::<()>("stop_session", json!({ "sessionId": jam }))
        .unwrap();
    b.wait_for("Ada's session ended", |state| {
        their_sessions(state) == their_jam(false)
    });
    // Bob leaves it: out at once.
    b.call::<()>(
        "leave_session",
        json!({ "friendId": ada_id, "sessionId": jam }),
    )
    .unwrap();
    a.wait_for("Bob gone from Jam", |state| {
        state["sessions"][0]["friends"] == json!([])
    });
    b.wait_for("Jam gone from Bob's list", |state| {
        state["friends"][0]["theirSessions"] == json!([])
    });

    a.call::<()>("remove_friend", json!({ "friendId": bob_id }))
        .unwrap();
    assert!(a.state()["friends"].as_array().unwrap().is_empty());
    assert_eq!(
        a.state()["sessions"][0]["friends"],
        json!([]),
        "a removed friend leaves every session"
    );
    assert_eq!(
        a.call::<()>("relink_agents", json!({ "friendId": bob_id })),
        Err("That friend is no longer in your list".into())
    );
    b.wait_for("Ada's removal", |state| {
        state["friends"][0]["link"] == json!({ "status": "removedYou" })
    });
    assert_eq!(
        b.call::<String>("create_pair_link", json!({ "friendId": ada_id })),
        Err("Ada removed you as a friend".into())
    );
    b.call::<()>("remove_friend", json!({ "friendId": ada_id }))
        .unwrap();
    assert!(b.state()["friends"].as_array().unwrap().is_empty());
    b.shutdown();

    // A session with nobody in it, and Cy, new to Ada, asks with its short code.
    let dir_c = TempDir::new().unwrap();
    let c = Instance::new(dir_c.path());
    c.call::<()>("set_notify_dev_servers", json!({ "on": false }))
        .unwrap();
    c.call::<()>("set_display_name", json!({ "name": "Cy" }))
        .unwrap();
    let night: String = a
        .call(
            "create_session",
            json!({ "name": "Game night", "invite": [], "share": edited, "start": true }),
        )
        .unwrap();
    let published = a.wait_for("the session's code published", |state| {
        state["sessions"][0]["codeStatus"] == "ready"
    });
    let code = published["sessions"][0]["code"].as_str().unwrap();
    c.call::<()>("enter_code", json!({ "code": code })).unwrap();
    let joining = c.state()["joining"].clone();
    assert_eq!(
        keys(&joining),
        [
            "check",
            "friendId",
            "hostName",
            "sessionName",
            "since",
            "status"
        ]
    );
    assert_eq!(
        (
            &joining["hostName"],
            &joining["sessionName"],
            &joining["status"]
        ),
        (&json!("Ada"), &json!("Game night"), &json!("waiting"))
    );
    assert_eq!(joining["friendId"], Value::Null);
    let asking = a.wait_for("Cy's request", |state| state["knocks"][0].is_object());
    let knock = &asking["knocks"][0];
    assert_eq!(
        (&knock["friendId"], &knock["name"], &knock["sessionId"]),
        (&Value::Null, &json!("Cy"), &json!(night))
    );
    assert_eq!(knock["check"], joining["check"], "both see the same digits");
    a.call::<()>("accept_knock", json!({ "id": knock["id"] }))
        .unwrap();
    let joined = c.wait_for("let in", |state| state["joining"]["status"] == "accepted");
    let ada_id = a.state()["id"].clone();
    assert_eq!(joined["joining"]["friendId"], ada_id);
    let night_told = c.wait_for("Ada's session among Cy's", |state| {
        their_sessions(state) == [(night.clone(), "Game night".to_owned(), true)]
    });
    assert!(
        night_told["friends"][0]["theirSessions"][0]["liveSince"].is_i64(),
        "since when, in unix ms"
    );
    let host = a.wait_for("Cy a friend and a member", |state| {
        state["friends"][0]["name"] == "Cy" && state["knocks"] == json!([])
    });
    let cy_id = &host["friends"][0]["id"];
    let night_now = host["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == night)
        .unwrap();
    assert_eq!(night_now["friends"], json!([cy_id]));
    c.call::<()>("cancel_join", json!({})).unwrap();
    assert_eq!(c.state()["joining"], Value::Null);

    a.shutdown();
    c.shutdown();
}
