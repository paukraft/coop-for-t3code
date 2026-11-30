//! The commands the UI calls; `src/types.ts` is the contract. A failure is a short message the
//! UI shows as is.

use std::collections::BTreeSet;
use std::str::FromStr;

use coop_core::seams::{ProjectInfo, T3Connection};
use coop_core::store::{Share, SharePolicy};
use coop_core::wire::pair::InviteError;
use coop_core::{EndpointId, FriendView, Node, RedeemError, RelayUrl, SessionError, Updates};
use tauri::ipc::Invoke;
use tauri::{AppHandle, Runtime, State};
use tauri_plugin_opener::OpenerExt;

use crate::backend::Backend;
use crate::dto::{AppState, CreatedInvite};

type Result<T> = std::result::Result<T, String>;

pub fn handler<R: Runtime>() -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        get_state,
        set_display_name,
        create_invite,
        cancel_invite,
        enter_code,
        cancel_join,
        remove_friend,
        list_projects,
        set_share_policy,
        create_session,
        update_session,
        invite_to_session,
        remove_from_session,
        start_session,
        stop_session,
        delete_session,
        new_session_code,
        knock,
        accept_session_invite,
        decline_session_invite,
        leave_session,
        set_show_in_t3,
        accept_knock,
        dismiss_knock,
        create_pair_link,
        open_port,
        close_port,
        set_auto_open,
        relink_agents,
        set_start_at_login,
        set_notify_dev_servers,
        set_relay_url,
        check_update,
        quit_app,
    ]
}

#[tauri::command]
async fn get_state<R: Runtime>(app: AppHandle<R>, backend: State<'_, Backend>) -> Result<AppState> {
    let node = backend.node(&app).await?;
    Ok(backend.state(&app, &node))
}

/// Needs no node: it also helps when the node can't start, as with a newer version's data.
#[tauri::command]
async fn check_update(updates: State<'_, Updates>) -> Result<Option<String>> {
    Ok(updates.newer().await.map(|version| version.to_string()))
}

#[tauri::command]
async fn set_display_name<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    name: String,
) -> Result<()> {
    if name.trim().is_empty() {
        return Err("Pick a name your friends will recognise".into());
    }
    backend
        .node(&app)
        .await?
        .set_display_name(&name)
        .map_err(human)
}

#[tauri::command]
async fn create_invite<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
) -> Result<CreatedInvite> {
    let invite = backend
        .node(&app)
        .await?
        .create_invite()
        .await
        .map_err(human)?;
    Ok(invite.into())
}

#[tauri::command]
async fn cancel_invite<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .cancel_invite(&id)
        .map_err(human)?;
    Ok(())
}

/// Asks by a friend invite or a session's code; `joining` follows the request.
#[tauri::command]
async fn enter_code<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    code: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    node.enter_code(&code).await.map_err(human)?;
    Ok(())
}

/// Stops asking, or dismisses how it ended; none is no error.
#[tauri::command]
async fn cancel_join<R: Runtime>(app: AppHandle<R>, backend: State<'_, Backend>) -> Result<()> {
    backend.node(&app).await?.cancel_join();
    Ok(())
}

#[tauri::command]
async fn remove_friend<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
) -> Result<()> {
    let removed = backend
        .node(&app)
        .await?
        .remove_friend(&parse_id(&friend_id)?)
        .map_err(human)?;
    removed.then_some(()).ok_or_else(gone)
}

#[tauri::command]
async fn list_projects<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
) -> Result<Vec<ProjectInfo>> {
    let node = backend.node(&app).await?;
    match node.t3_connection() {
        T3Connection::Connected { .. } => node.projects().await.map_err(human),
        T3Connection::Connecting => {
            Err("Still connecting to T3 Code. Try again in a moment.".into())
        }
        T3Connection::NotRunning => Err("T3 Code isn't running. Open it and try again.".into()),
        T3Connection::NotInstalled => Err("T3 Code isn't installed on this computer.".into()),
        T3Connection::Failed(reason) => Err(format!("Couldn't connect to T3 Code: {reason}")),
    }
}

#[tauri::command]
async fn set_share_policy<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    policy: SharePolicy,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let id = parse_id(&friend_id)?;
    node.set_share_policy(&id, policy).map_err(human)
}

#[tauri::command]
async fn create_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    name: String,
    invite: Vec<String>,
    share: Share,
    start: bool,
) -> Result<String> {
    backend
        .node(&app)
        .await?
        .create_session(&name, parse_ids(&invite)?, share, start)
        .await
        .map_err(human)
}

#[tauri::command]
async fn update_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
    name: String,
    share: Share,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .update_session(&session_id, &name, share)
        .map_err(human)
}

#[tauri::command]
async fn invite_to_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
    friend_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .invite_to_session(&session_id, &parse_id(&friend_id)?)
        .map_err(human)
}

/// A member, or an invite not taken yet.
#[tauri::command]
async fn remove_from_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
    friend_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .remove_from_session(&session_id, &parse_id(&friend_id)?)
        .map_err(human)
}

#[tauri::command]
async fn start_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .start_session(&session_id)
        .map_err(human)
}

#[tauri::command]
async fn stop_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .stop_session(&session_id)
        .map_err(human)
}

#[tauri::command]
async fn delete_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .delete_session(&session_id)
        .map_err(human)
}

#[tauri::command]
async fn new_session_code<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    session_id: String,
) -> Result<()> {
    backend
        .node(&app)
        .await?
        .new_session_code(&session_id)
        .await
        .map_err(human)
}

/// Asks an online friend for access, optionally naming one of their sessions I am in.
#[tauri::command]
async fn knock<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    session_id: Option<String>,
    text: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    node.knock(&friend.id, session_id.as_deref(), &text)
        .map_err(human)
}

/// Joins an online friend's session they invite me to.
#[tauri::command]
async fn accept_session_invite<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    session_id: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    node.accept_session_invite(&friend.id, &session_id)
        .map_err(human)
}

#[tauri::command]
async fn decline_session_invite<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    session_id: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    node.decline_session_invite(&friend.id, &session_id)
        .map_err(human)
}

/// Leaves an online friend's session I am in.
#[tauri::command]
async fn leave_session<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    session_id: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    node.leave_session(&friend.id, &session_id).map_err(human)
}

#[tauri::command]
async fn set_show_in_t3<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    on: bool,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let id = parse_id(&friend_id)?;
    node.set_hidden(&id, !on).map_err(human)
}

#[tauri::command]
async fn accept_knock<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    id: String,
) -> Result<()> {
    backend.node(&app).await?.accept_knock(&id).map_err(human)
}

/// Declines a knock; one gone already is no error.
#[tauri::command]
async fn dismiss_knock<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    id: String,
) -> Result<()> {
    backend.node(&app).await?.dismiss_knock(&id);
    Ok(())
}

#[tauri::command]
async fn create_pair_link<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
) -> Result<String> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    if friend.guest_port.is_none() {
        return Err(format!(
            "{}'s environment isn't ready yet. Try again in a moment.",
            friend.name
        ));
    }
    node.t3_pair_link(&friend.id).map_err(human)
}

/// Starts tunnelling a port the friend shares, unless it is open, and opens it in the browser
/// at `url` (one of the port's `urls`) or, without one, where it answers first.
#[tauri::command]
async fn open_port<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    remote_port: u16,
    url: Option<String>,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let friend = online_friend(&node, &friend_id)?;
    if !friend
        .shared_ports
        .iter()
        .any(|port| port.shared.port == remote_port)
    {
        return Err(format!("{} stopped sharing :{remote_port}", friend.name));
    }
    open_in_browser(&app, &node, &friend.id, remote_port, url.as_deref()).await
}

/// Opens `friend`'s `port` here, unless it is open, and then in the browser: at `url` if it is
/// one of the addresses the port answers on, else where it answers first. Opened from here,
/// not by the UI, so the UI can open no other host.
pub async fn open_in_browser<R: Runtime>(
    app: &AppHandle<R>,
    node: &Node,
    friend: &EndpointId,
    port: u16,
    url: Option<&str>,
) -> Result<()> {
    node.open_tunnel(friend, port).await.map_err(human)?;
    let urls = node
        .friend(friend)
        .and_then(|view| {
            view.shared_ports
                .into_iter()
                .find(|shared| shared.shared.port == port)
        })
        .map(|shared| shared.urls())
        .unwrap_or_default();
    let url = match url {
        Some(url) => urls.iter().find(|known| *known == url),
        None => urls.first(),
    }
    .ok_or_else(|| format!(":{port} isn't open here anymore"))?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|error| error.to_string())
}

/// Stops tunnelling a port the friend shares; closing a closed one does nothing.
#[tauri::command]
async fn close_port<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    remote_port: u16,
) -> Result<()> {
    let node = backend.node(&app).await?;
    node.close_tunnel(&parse_id(&friend_id)?, remote_port)
        .map_err(|_| gone())?;
    Ok(())
}

#[tauri::command]
async fn set_auto_open<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
    on: bool,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let id = parse_id(&friend_id)?;
    node.set_auto_open_ports(&id, on).map_err(human)
}

#[tauri::command]
async fn relink_agents<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    friend_id: String,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let id = parse_id(&friend_id)?;
    node.relink_agents(&id).map_err(human)
}

#[tauri::command]
async fn set_start_at_login<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    on: bool,
) -> Result<()> {
    backend.set_start_at_login(&app, on)
}

#[tauri::command]
async fn set_notify_dev_servers<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    on: bool,
) -> Result<()> {
    let node = backend.node(&app).await?;
    node.store()
        .update(|state| state.mute_dev_server_notifications = !on)
        .map_err(human)
}

#[tauri::command]
async fn set_relay_url<R: Runtime>(
    app: AppHandle<R>,
    backend: State<'_, Backend>,
    url: Option<String>,
) -> Result<()> {
    let node = backend.node(&app).await?;
    let relay_url = url.as_deref().map(parse_relay_url).transpose()?;
    let changed = node
        .store()
        .update(|state| {
            let changed = state.relay_url != relay_url;
            state.relay_url = relay_url;
            changed
        })
        .map_err(human)?;
    if changed {
        backend.restart(&app).await?;
    }
    Ok(())
}

#[tauri::command]
fn quit_app<R: Runtime>(app: AppHandle<R>) {
    app.exit(0);
}

fn parse_relay_url(url: &str) -> Result<RelayUrl> {
    let invalid = || "Relay URL must look like https://relay.example.com".to_owned();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(invalid());
    }
    RelayUrl::from_str(url).map_err(|_| invalid())
}

fn parse_id(id: &str) -> Result<EndpointId> {
    EndpointId::from_str(id).map_err(|_| gone())
}

fn parse_ids(ids: &[String]) -> Result<BTreeSet<EndpointId>> {
    ids.iter().map(|id| parse_id(id)).collect()
}

/// The friend, if they are connected right now.
fn online_friend(node: &Node, id: &str) -> Result<FriendView> {
    let friend = node.friend(&parse_id(id)?).ok_or_else(gone)?;
    if friend.removed_by_peer {
        Err(format!("{} removed you as a friend", friend.name))
    } else if !friend.online {
        Err(format!("{} is offline", friend.name))
    } else {
        Ok(friend)
    }
}

fn gone() -> String {
    "That friend is no longer in your list".into()
}

/// What to tell the user about a failure from the node.
fn human(error: anyhow::Error) -> String {
    if let Some(error) = error.downcast_ref::<InviteError>() {
        return match error {
            InviteError::NotAnInvite => {
                "That isn't an invite or a session's code. Codes look like K7QM-2XPD; links start with coop-for-t3code://."
                    .into()
            }
            InviteError::Malformed => {
                "That invite is incomplete. Copy the whole code and try again.".into()
            }
            InviteError::Version(_) => {
                "This invite is from a newer version of Co-op for T3 Code. Update the app first.".into()
            }
        };
    }
    if let Some(error) = error.downcast_ref::<SessionError>() {
        return match error {
            SessionError::BadName => "Give the session a name of up to 64 characters".into(),
            SessionError::NotAFriend(_) => gone(),
            SessionError::Unknown(_) => "That session is gone".into(),
            SessionError::NoSuchKnock(_) => "That request is gone".into(),
            SessionError::NoSession => {
                "They asked for no session. Share something with them instead.".into()
            }
            SessionError::NotRunning => {
                "That session stopped. Start it again; they can ask once more.".into()
            }
        };
    }
    if let Some(error) = error.downcast_ref::<RedeemError>() {
        return match error {
            RedeemError::OwnInvite => "That's your own invite. Send it to a friend instead.".into(),
            RedeemError::OwnSession => {
                "That's your own session's code. Send it to whoever should join.".into()
            }
            RedeemError::Unreachable(_) => {
                "Couldn't reach whoever made this code. They need to be online with Co-op for T3 Code running.".into()
            }
            RedeemError::NoSuchCode => "Nobody answers to this code. Check it for typos and that their app is open: an invite's code works for an hour, a session's while the session runs. Or ask for the full link.".into(),
            RedeemError::Offline => "You seem to be offline. Codes need the internet, unless you're both on the same network.".into(),
            RedeemError::CodeGone => {
                "That code no longer works: it was used, cancelled or replaced, or has expired. Ask for a new one.".into()
            }
            RedeemError::Busy => {
                "They can't take more requests right now. Try again in a minute.".into()
            }
            RedeemError::Mismatch => {
                "Whoever answered this code isn't who it was made for. Ask for the full link instead.".into()
            }
        };
    }
    error.to_string()
}
