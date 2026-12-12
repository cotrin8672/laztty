//! Authenticated IPC for local panes and their inline surfaces.
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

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

/// Typed request sent over the surface named-pipe protocol.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PipeRequest {
    /// Authenticate a client connection (`{"op":"hello","token":"...","v":3}`).
    Hello { v: u8, token: String },
    /// Request an inline HTML surface (`{"html":"...","op":"open","size":...,"v":3}`).
    Open {
        v: u8,
        html: PathBuf,
        size: CellSize,
    },
}

impl PipeRequest {
    pub fn hello(token: impl Into<String>) -> Self {
        Self::Hello {
            v: PROTOCOL_VERSION,
            token: token.into(),
        }
    }

    pub fn open(html: PathBuf, size: CellSize) -> Self {
        Self::Open {
            v: PROTOCOL_VERSION,
            html,
            size,
        }
    }

    pub fn validate_open(&self) -> Result<(&Path, CellSize)> {
        let Self::Open { v, html, size } = self else {
            bail!("expected version {PROTOCOL_VERSION} open request");
        };
        ensure!(
            *v == PROTOCOL_VERSION,
            "expected version {PROTOCOL_VERSION} open request"
        );
        size.validate()?;
        ensure!(html.is_absolute(), "expected an absolute HTML file path");
        Ok((html.as_path(), *size))
    }
}

impl Serialize for PipeRequest {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Emit fields in lexicographical key order to match `serde_json::json!`.
        match self {
            Self::Hello { v, token } => {
                #[derive(Serialize)]
                struct WireHello<'a> {
                    op: &'static str,
                    token: &'a str,
                    v: u8,
                }
                WireHello {
                    op: "hello",
                    token,
                    v: *v,
                }
                .serialize(serializer)
            }
            Self::Open { v, html, size } => {
                #[derive(Serialize)]
                struct WireOpen<'a> {
                    html: &'a Path,
                    op: &'static str,
                    size: CellSize,
                    v: u8,
                }
                WireOpen {
                    html,
                    op: "open",
                    size: *size,
                    v: *v,
                }
                .serialize(serializer)
            }
        }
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
    /// Page-submitted JSON value (`{"event":...,"ok":true}`).
    Event { event: Value },
    /// Protocol or host error (`{"error":"...","ok":false}`).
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
    // Keep fields in lexicographical key order to match `serde_json::json!`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    event: Option<Value>,
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
}

impl From<PipeReply> for WirePipeReply {
    fn from(reply: PipeReply) -> Self {
        match reply {
            PipeReply::Ack => Self {
                error: None,
                event: None,
                ok: true,
                ticket: None,
            },
            PipeReply::Ready { ticket } => Self {
                error: None,
                event: None,
                ok: true,
                ticket: Some(ticket),
            },
            PipeReply::Event { event } => Self {
                error: None,
                event: Some(event),
                ok: true,
                ticket: None,
            },
            PipeReply::Error { error } => Self {
                error: Some(error),
                event: None,
                ok: false,
                ticket: None,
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
    use super::{CellSize, PROTOCOL_VERSION, PipeReply, PipeRequest};
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn pipe_request_round_trips_and_matches_lexicographical_json_key_order() {
        let hello = PipeRequest::hello("secret-token");
        let hello_json = serde_json::to_string(&hello).unwrap();
        assert_eq!(
            hello_json,
            serde_json::to_string(&json!({
                "v": PROTOCOL_VERSION,
                "op": "hello",
                "token": "secret-token",
            }))
            .unwrap()
        );
        assert_eq!(
            serde_json::from_str::<PipeRequest>(&hello_json).unwrap(),
            hello
        );

        // Also accepts legacy field order (`v`, `op`, `token`).
        assert_eq!(
            serde_json::from_str::<PipeRequest>(r#"{"v":3,"op":"hello","token":"secret-token"}"#)
                .unwrap(),
            hello
        );

        let open = PipeRequest::open(
            PathBuf::from(r"C:\forms\demo.html"),
            CellSize { rows: 8, cols: 40 },
        );
        let open_json = serde_json::to_string(&open).unwrap();
        assert_eq!(
            open_json,
            r#"{"html":"C:\\forms\\demo.html","op":"open","size":{"rows":8,"cols":40},"v":3}"#
        );
        assert_eq!(
            serde_json::from_str::<PipeRequest>(&open_json).unwrap(),
            open
        );

        // Rejects unknown op and unknown fields.
        for invalid in [
            r#"{"v":3,"op":"unknown","token":"x"}"#,
            r#"{"v":3,"op":"hello","token":"x","extra":1}"#,
            r#"{"v":3,"op":"open","html":"C:\\a.html","size":{"rows":1,"cols":1},"extra":true}"#,
        ] {
            assert!(
                serde_json::from_str::<PipeRequest>(invalid).is_err(),
                "expected invalid request to fail: {invalid}"
            );
        }
    }

    #[test]
    fn pipe_reply_round_trips_and_matches_legacy_json_macro_key_order() {
        let cases = [
            (PipeReply::Ack, json!({"ok": true})),
            (
                PipeReply::Ready {
                    ticket: "0123456789abcdef0123456789abcdef".into(),
                },
                json!({"ok": true, "ticket": "0123456789abcdef0123456789abcdef"}),
            ),
            (
                PipeReply::Event {
                    event: json!({"text": "日本語 🚃"}),
                },
                json!({"ok": true, "event": {"text": "日本語 🚃"}}),
            ),
            (
                PipeReply::Event { event: json!(null) },
                json!({"ok": true, "event": null}),
            ),
            (
                PipeReply::error("pane busy"),
                json!({"ok": false, "error": "pane busy"}),
            ),
        ];

        for (reply, expected_value) in cases {
            let encoded = serde_json::to_string(&reply).unwrap();
            let expected_json = serde_json::to_string(&expected_value).unwrap();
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
