//! Native notifications for ports friends start sharing ("Max started a dev server on :5173"),
//! which a click opens in the browser where the platform reports clicks; for people asking to
//! join ("Max wants to join Game jam") and friends inviting me ("Pau invites you to Game jam"),
//! as often as core raises them; and for the answer to my own request to join, which may come
//! long after the panel closed.
//!
//! Also adds friends to T3 Code by itself: the first time one shares something T3 Code shows,
//! and again when T3 Code turns out to keep a dead connection to them, it opens T3 Code's pairing
//! for them ([`Node::offer_pairing`]) and says so.

use coop_core::wire::control::{PeerState, SessionInfo};
use coop_core::{EndpointId, JoinStatus, Joining, Knock, Node, NodeEvent, SharedPortView};
use tauri::async_runtime;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_notification::{
    ActiveNotification, NotificationBuilder, NotificationExt, PermissionState,
};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::broadcast::error::RecvError;

use crate::backend::Backend;
use crate::commands;

/// What a notification is about, in its extra payload.
const FRIEND: &str = "friend";
const PORT: &str = "port";
/// The action id of a click on the notification itself.
const TAP: &str = "tap";

/// Opens the port a clicked notification is about. Called once at setup.
pub fn setup<R: Runtime>(app: &AppHandle<R>) -> tauri_plugin_notification::Result<()> {
    let handle = app.clone();
    app.notification().on_action(move |action| {
        if action.action_id() != TAP {
            return;
        }
        let Some((friend, port)) = action.notification().and_then(target) else {
            return;
        };
        let handle = handle.clone();
        async_runtime::spawn(async move {
            if let Err(error) = open(&handle, friend, port).await {
                tracing::warn!("opening :{port} from a notification: {error}");
            }
        });
    })
}

/// Announces every port a friend starts sharing, everyone asking to join, every invite and how
/// my own request to join ended, and adds friends to T3 Code when they first share with me, while the node
/// runs.
pub async fn announce<R: Runtime>(app: AppHandle<R>, node: Node) {
    let mut events = node.events();
    // When the request to join I saw waiting started: its answer is worth a notification, one
    // that came at once (while I looked) is not.
    let mut waiting = None;
    loop {
        match events.recv().await {
            Ok(NodeEvent::PortShared { friend, port }) => port_shared(&app, &node, friend, port),
            Ok(NodeEvent::Knocked(knock)) => knocked(&app, &node, &knock),
            Ok(NodeEvent::Invited { friend, session }) => invited(&app, &node, friend, &session),
            Ok(NodeEvent::Joining) => match node.joining() {
                Some(joining) if joining.status == JoinStatus::Waiting => {
                    waiting = Some(joining.since);
                }
                Some(joining) if waiting == Some(joining.since) => {
                    waiting = None;
                    answered(&app, &joining);
                }
                _ => waiting = None,
            },
            // What they share, or whether they are online, changed.
            Ok(NodeEvent::Link(friend)) => add_to_t3(&app, &node, friend),
            // T3 Code connected, T3 Code turned out to hold a dead connection to someone
            // (stored), or something was missed: anyone may be due.
            Ok(NodeEvent::T3 | NodeEvent::State) | Err(RecvError::Lagged(_)) => {
                for friend in node.friends() {
                    add_to_t3(&app, &node, friend.id);
                }
            }
            Ok(_) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

/// Opens T3 Code's pairing for `friend` if core says it is due, and says why. T3 Code asks the
/// user to confirm; the UI's "Add to T3 Code" stays for when they don't.
fn add_to_t3<R: Runtime>(app: &AppHandle<R>, node: &Node, friend: EndpointId) {
    let link = match node.offer_pairing(&friend) {
        Ok(Some(link)) => link,
        Ok(None) => return,
        Err(error) => return tracing::warn!("adding a friend to T3 Code: {error:#}"),
    };
    if let Err(error) = app.opener().open_url(&link, None::<&str>) {
        return tracing::warn!("opening T3 Code's pairing: {error}");
    }
    let Some(view) = node.friend(&friend) else {
        return;
    };
    let repair = node.store().read(|state| {
        state
            .friends
            .get(&friend)
            .is_some_and(|friend| friend.guest.dead_credential)
    });
    if permitted(app) {
        let (title, body) = if repair {
            repairing_text(&view.name)
        } else {
            pairing_text(&view.name, view.remote.as_ref())
        };
        show(app.notification().builder().title(title).body(body));
    }
}

fn port_shared<R: Runtime>(app: &AppHandle<R>, node: &Node, friend: EndpointId, port: u16) {
    if node
        .store()
        .read(|state| state.mute_dev_server_notifications)
    {
        return;
    }
    let Some(view) = node.friend(&friend) else {
        return;
    };
    let Some(shared) = view.shared_ports.iter().find(|p| p.shared.port == port) else {
        return;
    };
    if !permitted(app) {
        return;
    }
    let (title, body) = text(&view.name, shared);
    show(
        app.notification()
            .builder()
            .title(title)
            .body(body)
            .extra(FRIEND, friend.to_string())
            .extra(PORT, port),
    );
}

/// Not muted with dev servers: someone asking is no background noise, and core already keeps
/// it to one every few minutes per friend, and every few seconds for people new to me.
fn knocked<R: Runtime>(app: &AppHandle<R>, node: &Node, knock: &Knock) {
    let session = node.store().read(|state| {
        let session = state.sessions.get(knock.session.as_ref()?)?;
        Some((session.name.clone(), session.is_live()))
    });
    if !permitted(app) {
        return;
    }
    let session = session.as_ref().map(|(name, live)| (name.as_str(), *live));
    let (title, body) = knock_text(knock, session);
    show(app.notification().builder().title(title).body(body));
}

/// A friend invites me to a session; core keeps it to one every few minutes per friend.
fn invited<R: Runtime>(app: &AppHandle<R>, node: &Node, friend: EndpointId, session: &SessionInfo) {
    let Some(view) = node.friend(&friend) else {
        return;
    };
    if permitted(app) {
        let (title, body) = invite_text(&view.name, session);
        show(app.notification().builder().title(title).body(body));
    }
}

/// How my request ended, once it waited.
fn answered<R: Runtime>(app: &AppHandle<R>, joining: &Joining) {
    if let Some((title, body)) = answer_text(joining)
        && permitted(app)
    {
        show(app.notification().builder().title(title).body(body));
    }
}

fn show<R: Runtime>(notification: NotificationBuilder<R>) {
    if let Err(error) = notification.show() {
        tracing::warn!("showing a notification: {error}");
    }
}

/// Asks for permission the first time there is something to show, rather than at launch.
fn permitted<R: Runtime>(app: &AppHandle<R>) -> bool {
    let notification = app.notification();
    match notification.permission_state() {
        Ok(PermissionState::Granted) => true,
        Ok(PermissionState::Denied) | Err(_) => false,
        Ok(_) => matches!(
            notification.request_permission(),
            Ok(PermissionState::Granted)
        ),
    }
}

/// Title and body: what started, and where it answers here or how to open it.
fn text(friend: &str, port: &SharedPortView) -> (String, String) {
    let shared = &port.shared;
    let title = if shared.project_title.is_some() {
        format!("{friend} started a dev server on :{}", shared.port)
    } else {
        format!("{friend} shared port :{}", shared.port)
    };
    let what = [&shared.project_title, &shared.label]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" · ");
    let urls = port.urls();
    let how = match (urls.first(), port.local_port) {
        (Some(url), Some(local)) => {
            let at = url.trim_start_matches("http://");
            if local == shared.port {
                format!("Ready at {at}.")
            } else {
                format!(":{} is busy here: ready at {at}.", shared.port)
            }
        }
        _ => "Click to open it in your browser.".to_owned(),
    };
    let body = if what.is_empty() {
        how
    } else {
        format!("{what}. {how}")
    };
    (title, body)
}

/// Title and body: who asks (someone new marked so, with the digits to check), for which
/// session (`name`, live; without one, someone new asks to be friends), and a friend's note.
fn knock_text(knock: &Knock, session: Option<(&str, bool)>) -> (String, String) {
    let name = &knock.name;
    if let Some(check) = &knock.check {
        // Marked before the name, which they chose: nothing in it pushes the mark out of view.
        let title = match session {
            Some((session, _)) => format!("New: {name} wants to join {session}"),
            None => format!("New: {name} wants to be friends"),
        };
        let body = format!("Someone new. Before you accept, check they see {check}.");
        return (title, body);
    }
    let (title, open) = match session {
        Some((session, true)) => (
            format!("{name} wants to join {session}"),
            "Open Co-op to let them in.",
        ),
        Some((session, false)) => (
            format!("{name} asks you to start {session}"),
            "Open Co-op to start it with them.",
        ),
        None => (
            format!("{name} asks for access"),
            "Open Co-op to share with them.",
        ),
    };
    let body = if knock.text.is_empty() {
        open.to_owned()
    } else {
        knock.text.clone()
    };
    (title, body)
}

/// Title and body: who invites me to which session, and how to answer.
fn invite_text(host: &str, session: &SessionInfo) -> (String, String) {
    let body = if session.live {
        "It's running. Open Co-op to join."
    } else {
        "Open Co-op to join or decline."
    };
    (
        format!("{host} invites you to {}", session.name),
        body.into(),
    )
}

/// Title and body for how my request ended; `None` while it waits.
fn answer_text(joining: &Joining) -> Option<(String, String)> {
    let host = &joining.host_name;
    let request = match &joining.session_name {
        Some(session) => format!("Your request to join {session}"),
        None => "Your friend request".to_owned(),
    };
    Some(match (joining.status, &joining.session_name) {
        (JoinStatus::Waiting, _) => return None,
        (JoinStatus::Accepted, Some(session)) => (
            format!("You're in {session}"),
            format!("{host} let you in."),
        ),
        (JoinStatus::Accepted, None) => (
            format!("You and {host} are friends"),
            format!("{host} accepted your request."),
        ),
        (JoinStatus::Declined, Some(_)) => (
            format!("{host} didn't let you in"),
            format!("{request} was declined."),
        ),
        (JoinStatus::Declined, None) => (
            format!("{host} didn't accept"),
            format!("{request} was declined."),
        ),
        (JoinStatus::NotRunning, session) => (
            format!("{} isn't running", session.as_deref().unwrap_or("It")),
            format!("{host} stopped it. Ask them to start it, then try again."),
        ),
        (JoinStatus::TimedOut, _) => (
            format!("{host} didn't answer"),
            format!("{request} timed out. Try again."),
        ),
        (JoinStatus::Unreachable, _) => (
            format!("Lost {host}"),
            format!("{request} ended. Try again once they're back."),
        ),
    })
}

/// Title and body: who is being added, what they share with me, and that T3 Code asks once.
fn pairing_text(name: &str, remote: Option<&PeerState>) -> (String, String) {
    let projects = remote
        .map(|remote| remote.projects.as_slice())
        .unwrap_or_default();
    let live = remote
        .and_then(|remote| remote.sessions.iter().find(|session| session.live))
        .map(|session| session.name.as_str());
    let shares = match (projects, live) {
        ([one], _) => format!("{name} shares {one} with you."),
        ([first, rest @ ..], _) => {
            let more = rest.len();
            let projects = if more == 1 { "project" } else { "projects" };
            format!("{name} shares {first} and {more} more {projects} with you.")
        }
        ([], Some(session)) => format!("You're in {name}'s session {session}."),
        ([], None) => format!("{name} shares with you."),
    };
    (
        format!("Adding {name} to T3 Code"),
        format!("{shares} T3 Code asks you once to confirm."),
    )
}

/// Title and body when T3 Code keeps a connection to them that lost its credential.
fn repairing_text(name: &str) -> (String, String) {
    (
        format!("Reconnecting {name} in T3 Code"),
        format!("T3 Code lost its access to {name}. Confirm there to get it back."),
    )
}

fn target(notification: &ActiveNotification) -> Option<(EndpointId, u16)> {
    let extra = notification.extra();
    let friend = extra.get(FRIEND)?.as_str()?.parse().ok()?;
    let port = u16::try_from(extra.get(PORT)?.as_u64()?).ok()?;
    Some((friend, port))
}

async fn open<R: Runtime>(app: &AppHandle<R>, friend: EndpointId, port: u16) -> Result<(), String> {
    let node = app.state::<Backend>().node(app).await?;
    commands::open_in_browser(app, &node, &friend, port, None).await
}

#[cfg(test)]
mod tests {
    use coop_core::SecretKey;
    use coop_core::wire::control::SharedPort;

    use super::*;

    fn port(project_title: Option<&str>, label: &str, local_port: Option<u16>) -> SharedPortView {
        SharedPortView {
            shared: SharedPort {
                port: 3000,
                project_title: project_title.map(Into::into),
                label: Some(label.into()),
                ..SharedPort::default()
            },
            local_port,
            named_host: Some("cool-game.benjamin.localhost".into()),
            error: None,
        }
    }

    #[test]
    fn says_what_started_and_where() {
        assert_eq!(
            text("benjamin", &port(Some("cool-game"), "vite", Some(3000))),
            (
                "benjamin started a dev server on :3000".into(),
                "cool-game · vite. Ready at cool-game.benjamin.localhost:3000.".into()
            )
        );
        assert_eq!(
            text("benjamin", &port(Some("cool-game"), "vite", Some(52011))).1,
            "cool-game · vite. :3000 is busy here: ready at cool-game.benjamin.localhost:52011."
        );
        assert_eq!(
            text("benjamin", &port(None, "Shared port", None)),
            (
                "benjamin shared port :3000".into(),
                "Shared port. Click to open it in your browser.".into()
            )
        );
    }

    #[test]
    fn says_who_is_added_to_t3_code_and_why() {
        let max = |projects: &[&str], live: bool| {
            let remote = PeerState {
                projects: projects.iter().map(|&p| p.into()).collect(),
                sessions: vec![SessionInfo {
                    id: "jam".into(),
                    name: "Game jam".into(),
                    live,
                    live_since: None,
                }],
                ..PeerState::default()
            };
            pairing_text("Max", Some(&remote))
        };
        assert_eq!(
            max(&["cool-game"], false),
            (
                "Adding Max to T3 Code".into(),
                "Max shares cool-game with you. T3 Code asks you once to confirm.".into()
            )
        );
        assert_eq!(
            max(&["cool-game", "api", "blog"], true).1,
            "Max shares cool-game and 2 more projects with you. T3 Code asks you once to confirm."
        );
        assert_eq!(
            max(&[], true).1,
            "You're in Max's session Game jam. T3 Code asks you once to confirm."
        );
        assert_eq!(
            repairing_text("Max"),
            (
                "Reconnecting Max in T3 Code".into(),
                "T3 Code lost its access to Max. Confirm there to get it back.".into()
            )
        );
    }

    fn knock(name: &str, check: Option<&str>, text: &str) -> Knock {
        Knock {
            id: "k".into(),
            friend: check.is_none().then(|| SecretKey::generate().public()),
            name: name.into(),
            session: Some("jam".into()),
            text: text.into(),
            check: check.map(Into::into),
            at: Default::default(),
        }
    }

    #[test]
    fn says_who_asks_for_what() {
        let max = knock("Max", None, "Can we keep going?");
        assert_eq!(
            knock_text(&max, Some(("Game jam", true))),
            (
                "Max wants to join Game jam".into(),
                "Can we keep going?".into()
            )
        );
        assert_eq!(
            knock_text(&knock("Max", None, ""), Some(("Game jam", false))),
            (
                "Max asks you to start Game jam".into(),
                "Open Co-op to start it with them.".into()
            )
        );
        assert_eq!(
            knock_text(&knock("Max", None, ""), None),
            (
                "Max asks for access".into(),
                "Open Co-op to share with them.".into()
            )
        );
        assert_eq!(
            knock_text(&knock("Robin", Some("4821"), ""), Some(("Game jam", true))),
            (
                "New: Robin wants to join Game jam".into(),
                "Someone new. Before you accept, check they see 4821.".into()
            )
        );
        assert_eq!(
            knock_text(&knock("Robin", Some("4821"), ""), None).0,
            "New: Robin wants to be friends"
        );
    }

    #[test]
    fn says_who_invites_me_where() {
        let jam = |live| SessionInfo {
            id: "jam".into(),
            name: "Game jam".into(),
            live,
            live_since: None,
        };
        assert_eq!(
            invite_text("Pau", &jam(true)),
            (
                "Pau invites you to Game jam".into(),
                "It's running. Open Co-op to join.".into()
            )
        );
        assert_eq!(
            invite_text("Pau", &jam(false)).1,
            "Open Co-op to join or decline."
        );
    }

    #[test]
    fn says_how_my_request_ended() {
        let joining = |session: Option<&str>, status| Joining {
            host: SecretKey::generate().public(),
            host_name: "Pau".into(),
            friend: None,
            session_name: session.map(Into::into),
            check: Some("4821".into()),
            since: Default::default(),
            status,
        };
        assert_eq!(answer_text(&joining(None, JoinStatus::Waiting)), None);
        let said = |status| answer_text(&joining(Some("Game jam"), status)).unwrap();
        assert_eq!(
            said(JoinStatus::Accepted),
            ("You're in Game jam".into(), "Pau let you in.".into())
        );
        assert_eq!(said(JoinStatus::Declined).0, "Pau didn't let you in");
        assert_eq!(said(JoinStatus::NotRunning).0, "Game jam isn't running");
        assert_eq!(
            said(JoinStatus::TimedOut).1,
            "Your request to join Game jam timed out. Try again."
        );
        assert_eq!(said(JoinStatus::Unreachable).0, "Lost Pau");
        let said = |status| answer_text(&joining(None, status)).unwrap();
        assert_eq!(
            said(JoinStatus::Accepted),
            (
                "You and Pau are friends".into(),
                "Pau accepted your request.".into()
            )
        );
        assert_eq!(
            said(JoinStatus::Declined),
            (
                "Pau didn't accept".into(),
                "Your friend request was declined.".into()
            )
        );
    }
}
