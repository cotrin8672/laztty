//! Authenticated IPC for local panes and their inline surfaces.
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[cfg(windows)]
mod control;
#[cfg(windows)]
mod security;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod socket;
#[cfg(windows)]
pub use control::{
    ForwardChord, MountId, MountSpec, Navigation, PageOutcome, SocketHost, WebviewAsset,
    WebviewCommand, WebviewEvent,
};
#[cfg(windows)]
pub use server::{AnchorReady, Responder, ServerEvent, SurfaceServer};

pub const PIPE_ENV: &str = "LAZTTY_SURFACE_PIPE";
pub const TOKEN_ENV: &str = "LAZTTY_SURFACE_TOKEN";
pub const ORZMA_SOCK_ENV: &str = "ORZMA_SOCK";
pub const ORZMA_TOKEN_ENV: &str = "ORZMA_TOKEN";
pub const PANE_IPC_ENV: [&str; 4] = [PIPE_ENV, TOKEN_ENV, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV];
pub const PIPE_PREFIX: &str = r"\\.\pipe\laztty-surface-";
pub const MAX_EVENT: usize = 64 * 1024;
pub const MAX_OPEN_LINE: usize = 256 * 1024;
// Version 2 used pane-relative coordinates and had no placement handshake.
pub const PROTOCOL_VERSION: u8 = 3;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CellRect {
    pub row: u16,
    pub col: u16,
    pub rows: u16,
    pub cols: u16,
}

impl CellRect {
    pub fn validate(self) -> Result<()> {
        CellSize {
            rows: self.rows,
            cols: self.cols,
        }
        .validate()
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CellSize {
    pub rows: u16,
    pub cols: u16,
}

impl CellSize {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.rows > 0 && self.cols > 0,
            "rows and cols must be positive"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u8,
    pub op: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub v: u8,
    pub op: String,
    pub html: PathBuf,
    pub size: CellSize,
}

impl Open {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.v == PROTOCOL_VERSION && self.op == "open",
            "expected version {PROTOCOL_VERSION} open request"
        );
        self.size.validate()?;
        ensure!(
            self.html.is_absolute(),
            "expected an absolute HTML file path"
        );
        Ok(())
    }
}

/// Typed reply sent over the surface named-pipe protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "WirePipeReply", into = "WirePipeReply")]
pub enum PipeReply {
    /// Handshake acknowledgement (`{"ok":true}`).
    Ack,
    /// Placement ticket issued after the pane registered the inline anchor (`{"ok":true,"ticket":"..."}`).
    Ready { ticket: String },
    /// Page-submitted JSON value (`{"ok":true,"event":...}`).
    Event { event: Value },
    /// Protocol or host error (`{"ok":false,"error":"..."}`).
    Error { error: String },
}

impl PipeReply {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            error: message.into(),
        }
    }

    pub fn into_ack(self) -> Result<()> {
        match self {
            Self::Ack => Ok(()),
            Self::Error { error } => bail!("{error}"),
            Self::Ready { .. } | Self::Event { .. } => bail!("invalid surface reply"),
        }
    }

    pub fn into_ticket(self) -> Result<String> {
        match self {
            Self::Ready { ticket } => Ok(ticket),
            Self::Error { error } => bail!("{error}"),
            Self::Ack | Self::Event { .. } => bail!("missing inline surface ticket"),
        }
    }

    pub fn into_event(self) -> Result<Value> {
        match self {
            Self::Event { event } => Ok(event),
            Self::Error { error } => bail!("{error}"),
            Self::Ack | Self::Ready { .. } => bail!("surface closed without a page event"),
        }
    }
}

fn deserialize_present_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePipeReply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    event: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl From<PipeReply> for WirePipeReply {
    fn from(reply: PipeReply) -> Self {
        match reply {
            PipeReply::Ack => Self {
                ok: true,
                ticket: None,
                event: None,
                error: None,
            },
            PipeReply::Ready { ticket } => Self {
                ok: true,
                ticket: Some(ticket),
                event: None,
                error: None,
            },
            PipeReply::Event { event } => Self {
                ok: true,
                ticket: None,
                event: Some(event),
                error: None,
            },
            PipeReply::Error { error } => Self {
                ok: false,
                ticket: None,
                event: None,
                error: Some(error),
            },
        }
    }
}

impl TryFrom<WirePipeReply> for PipeReply {
    type Error = &'static str;

    fn try_from(wire: WirePipeReply) -> std::result::Result<Self, &'static str> {
        match (wire.ok, wire.ticket, wire.event, wire.error) {
            (true, None, None, None) => Ok(Self::Ack),
            (true, Some(ticket), None, None) => Ok(Self::Ready { ticket }),
            (true, None, Some(event), None) => Ok(Self::Event { event }),
            (false, None, None, Some(error)) => Ok(Self::Error { error }),
            _ => Err("invalid surface pipe reply"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PipeReply;
    use serde_json::json;

    #[test]
    fn pipe_reply_round_trips_wire_json() {
        let cases = [
            (PipeReply::Ack, r#"{"ok":true}"#),
            (
                PipeReply::Ready {
                    ticket: "0123456789abcdef0123456789abcdef".into(),
                },
                r#"{"ok":true,"ticket":"0123456789abcdef0123456789abcdef"}"#,
            ),
            (
                PipeReply::Event {
                    event: json!({"text": "日本語 🚃"}),
                },
                r#"{"ok":true,"event":{"text":"日本語 🚃"}}"#,
            ),
            (
                PipeReply::Event { event: json!(null) },
                r#"{"ok":true,"event":null}"#,
            ),
            (
                PipeReply::error("pane busy"),
                r#"{"ok":false,"error":"pane busy"}"#,
            ),
        ];

        for (reply, expected_json) in cases {
            let encoded = serde_json::to_string(&reply).unwrap();
            assert_eq!(encoded, expected_json);
            let decoded: PipeReply = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, reply);
        }
    }

    #[test]
    fn pipe_reply_rejects_malformed_combinations() {
        for invalid in [
            r#"{"ok":false}"#,
            r#"{"ok":true,"error":"contradiction"}"#,
            r#"{"ok":true,"ticket":"abc","event":1}"#,
            r#"{"ok":true,"unknown":1}"#,
        ] {
            assert!(
                serde_json::from_str::<PipeReply>(invalid).is_err(),
                "expected invalid reply to fail: {invalid}"
            );
        }
    }

    #[test]
    fn pipe_reply_extractors_surface_errors_and_values() {
        assert!(PipeReply::Ack.into_ack().is_ok());
        assert_eq!(
            PipeReply::error("denied")
                .into_ack()
                .unwrap_err()
                .to_string(),
            "denied"
        );
        assert_eq!(
            PipeReply::Ready {
                ticket: "t1".into()
            }
            .into_ticket()
            .unwrap(),
            "t1"
        );
        assert_eq!(
            PipeReply::Event { event: json!(42) }.into_event().unwrap(),
            json!(42)
        );
        assert_eq!(
            PipeReply::Ack.into_ticket().unwrap_err().to_string(),
            "missing inline surface ticket"
        );
        assert_eq!(
            PipeReply::Ack.into_event().unwrap_err().to_string(),
            "surface closed without a page event"
        );
    }
}
