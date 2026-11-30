//! `coop/control/1`: one long-lived bi-stream per friend pair, opened by the side with the
//! lower endpoint id. Both sides send [`ControlMessage`] frames: their full [`PeerState`]
//! first and again whenever it changes, a heartbeat in between, and a knock now and then.
//!
//! Forward compatible both ways: unknown fields and message types are ignored, and every field
//! has a default, so either side may be the newer one.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ControlMessage {
    State(PeerState),
    Heartbeat,
    /// Guest → host: the sender asks the receiver for access, with a short note, optionally
    /// naming one of the receiver's sessions it is a member of, or invited to: that accepts
    /// the invite ([`PeerState::invites`]). No answer comes: the host answers by sharing, or
    /// not at all.
    Knock {
        #[serde(default)]
        session: Option<String>,
        #[serde(default)]
        text: String,
    },
    /// Guest → host: the sender leaves the receiver's session `session`, or declines the
    /// invite to it.
    Leave {
        session: String,
    },
    /// A message type from a newer version; ignored.
    #[serde(other)]
    Unknown,
}

/// What one side tells the other about itself and what it shares with it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PeerState {
    pub name: String,
    pub app_version: String,
    pub t3_version: Option<String>,
    /// T3 Code auth scopes the sender grants the receiver, in T3's legacy vocabulary.
    pub scopes: Vec<String>,
    /// The same grant as exact T3 Code scopes (T3's `permissions`).
    pub permissions: Vec<String>,
    /// Ports the receiver may tunnel to on the sender.
    pub ports: Vec<SharedPort>,
    /// Titles of the sender's projects the receiver can see.
    pub projects: Vec<String>,
    /// The sender's sessions the receiver is a member of, live or ended.
    pub sessions: Vec<SessionInfo>,
    /// The sender's sessions it invites the receiver to: a knock naming one joins it, a
    /// [`ControlMessage::Leave`] declines it.
    pub invites: Vec<SessionInfo>,
    /// The sender does not want what the receiver shares ("Show in T3 Code" off,
    /// [`crate::store::GuestData::hidden`]): the receiver serves it nothing until this clears.
    pub hidden: bool,
}

/// One of the sender's sessions, as its members see it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    /// Whether it runs. Kept beside `live_since` for apps from before it.
    pub live: bool,
    /// When it went live, by the sender's clock; `None` while ended, and from older apps.
    pub live_since: Option<DateTime<Utc>>,
}

/// A tunnelable port; project/thread are absent for manually shared ports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SharedPort {
    pub port: u16,
    pub project_id: Option<String>,
    pub project_title: Option<String>,
    pub thread_id: Option<String>,
    pub label: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_and_forward_compat() {
        let state = ControlMessage::State(PeerState {
            name: "Max".into(),
            scopes: vec!["orchestration:read".into()],
            ports: vec![SharedPort {
                port: 5173,
                project_id: Some("p".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["type"], "state");
        assert_eq!(json["ports"][0]["projectId"], "p");
        assert_eq!(
            serde_json::from_value::<ControlMessage>(json).unwrap(),
            state
        );

        let unknown: ControlMessage =
            serde_json::from_str(r#"{"type":"somethingNew","x":1}"#).unwrap();
        assert_eq!(unknown, ControlMessage::Unknown);
    }

    #[test]
    fn sessions_hiding_and_knocks_on_the_wire() {
        let state = PeerState {
            sessions: vec![SessionInfo {
                id: "s1".into(),
                name: "Jam".into(),
                live: true,
                live_since: None,
            }],
            invites: vec![SessionInfo {
                id: "s2".into(),
                name: "Art".into(),
                live: false,
                live_since: None,
            }],
            hidden: true,
            ..Default::default()
        };
        let json = serde_json::to_value(ControlMessage::State(state)).unwrap();
        assert_eq!(
            json["sessions"],
            serde_json::json!([{"id": "s1", "name": "Jam", "live": true, "liveSince": null}])
        );
        assert_eq!(
            json["invites"],
            serde_json::json!([{"id": "s2", "name": "Art", "live": false, "liveSince": null}])
        );
        assert_eq!(json["hidden"], true);

        let leave = ControlMessage::Leave {
            session: "s2".into(),
        };
        let json = serde_json::to_value(&leave).unwrap();
        assert_eq!(json, serde_json::json!({"type": "leave", "session": "s2"}));
        assert_eq!(
            serde_json::from_value::<ControlMessage>(json).unwrap(),
            leave
        );

        let knock = ControlMessage::Knock {
            session: Some("s1".into()),
            text: "let me in".into(),
        };
        let json = serde_json::to_value(&knock).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "knock", "session": "s1", "text": "let me in"})
        );
        assert_eq!(
            serde_json::from_value::<ControlMessage>(json).unwrap(),
            knock
        );
        let bare: ControlMessage = serde_json::from_str(r#"{"type":"knock"}"#).unwrap();
        assert_eq!(
            bare,
            ControlMessage::Knock {
                session: None,
                text: String::new()
            }
        );
    }
}
