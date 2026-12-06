//! WebSocket message types. Unknown types or fields fail deserialisation.

use serde::{Deserialize, Serialize};

use crate::room::StateUpdate;

/// Maximum accepted WebSocket message size in bytes.
pub const MAX_MESSAGE_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum ClientMsg {
    /// Clock sync probe. `t0` is the client's local time in ms.
    Ping {
        t0: f64,
    },
    // Unit-like variants are written as empty structs so `deny_unknown_fields` applies.
    /// Ask for a fresh full state.
    GetState {},
    Play {},
    Pause {},
    Seek {
        position: f64,
    },
    Skip {
        delta: f64,
    },
    Ended {},
    /// The client's video element reported its duration in seconds.
    Duration {
        duration: f64,
    },
    // Host only:
    Approve {
        id: String,
    },
    Deny {
        id: String,
    },
    Kick {
        id: String,
    },
    HostOnlyControls {
        enabled: bool,
    },
}

impl ClientMsg {
    /// Basic size checks on string fields (numbers are checked by the room).
    pub fn is_well_formed(&self) -> bool {
        match self {
            ClientMsg::Approve { id } | ClientMsg::Deny { id } | ClientMsg::Kick { id } => {
                !id.is_empty() && id.len() <= 64
            }
            ClientMsg::Ping { t0 } => t0.is_finite(),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LobbyEntry {
    pub id: String,
    pub name: String,
    /// Server time (ms) when the guest asked to join.
    pub requested_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantEntry {
    pub id: String,
    pub name: String,
    pub is_host: bool,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "hello")]
    Hello {
        role: &'static str,
        name: String,
        id: String,
        status: &'static str,
    },
    #[serde(rename = "pong")]
    Pong { t0: f64, ts: i64 },
    #[serde(rename = "state", rename_all = "camelCase")]
    State {
        version: u64,
        playing: bool,
        position: f64,
        server_time: i64,
        duration: Option<f64>,
        host_only: bool,
        by: Option<String>,
        action: Option<String>,
    },
    #[serde(rename = "lobby:status")]
    LobbyStatus { status: &'static str },
    #[serde(rename = "lobby:update")]
    LobbyUpdate {
        pending: Vec<LobbyEntry>,
        participants: Vec<ParticipantEntry>,
        #[serde(rename = "maxGuests")]
        max_guests: usize,
    },
    #[serde(rename = "participants")]
    Participants { participants: Vec<ParticipantEntry> },
    #[serde(rename = "auth:approved")]
    AuthApproved,
    #[serde(rename = "auth:denied")]
    AuthDenied,
    #[serde(rename = "auth:kicked")]
    AuthKicked,
    #[serde(rename = "error")]
    Error { message: String },
}

impl ServerMsg {
    pub fn to_json(&self) -> String {
        // Serialising these types cannot fail.
        serde_json::to_string(self).expect("serialise server message")
    }

    pub fn error(message: impl Into<String>) -> Self {
        ServerMsg::Error {
            message: message.into(),
        }
    }
}

impl From<StateUpdate> for ServerMsg {
    fn from(s: StateUpdate) -> Self {
        ServerMsg::State {
            version: s.version,
            playing: s.playing,
            position: s.position,
            server_time: s.server_time,
            duration: s.duration,
            host_only: s.host_only,
            by: s.by,
            action: s.action,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_messages() {
        assert_eq!(
            serde_json::from_str::<ClientMsg>(r#"{"type":"play"}"#).unwrap(),
            ClientMsg::Play {}
        );
        assert_eq!(
            serde_json::from_str::<ClientMsg>(r#"{"type":"seek","position":12.5}"#).unwrap(),
            ClientMsg::Seek { position: 12.5 }
        );
        assert_eq!(
            serde_json::from_str::<ClientMsg>(r#"{"type":"hostOnlyControls","enabled":true}"#)
                .unwrap(),
            ClientMsg::HostOnlyControls { enabled: true }
        );
        assert_eq!(
            serde_json::from_str::<ClientMsg>(r#"{"type":"getState"}"#).unwrap(),
            ClientMsg::GetState {}
        );
    }

    #[test]
    fn rejects_malformed_messages() {
        for bad in [
            r#"{"type":"seek"}"#,
            r#"{"type":"seek","position":"10"}"#,
            r#"{"type":"seek","position":1,"extra":2}"#,
            r#"{"type":"play","x":1}"#,
            r#"{"type":"explode"}"#,
            r#"{"position":1}"#,
            r#"[1,2,3]"#,
            r#"not json"#,
        ] {
            assert!(
                serde_json::from_str::<ClientMsg>(bad).is_err(),
                "should reject {bad}"
            );
        }
    }

    #[test]
    fn checks_id_lengths() {
        assert!(!ClientMsg::Kick { id: String::new() }.is_well_formed());
        assert!(!ClientMsg::Kick { id: "x".repeat(65) }.is_well_formed());
        assert!(ClientMsg::Kick { id: "abc".into() }.is_well_formed());
    }

    #[test]
    fn server_messages_have_expected_shape() {
        let v: serde_json::Value =
            serde_json::from_str(&ServerMsg::AuthApproved.to_json()).unwrap();
        assert_eq!(v["type"], "auth:approved");
        let v: serde_json::Value = serde_json::from_str(
            &ServerMsg::State {
                version: 3,
                playing: true,
                position: 1.5,
                server_time: 10,
                duration: None,
                host_only: false,
                by: Some("Sam".into()),
                action: Some("play".into()),
            }
            .to_json(),
        )
        .unwrap();
        assert_eq!(v["type"], "state");
        assert_eq!(v["serverTime"], 10);
        assert_eq!(v["hostOnly"], false);
    }
}
