//! Laztty additions only. Legacy operations retain upstream parsing, including
//! unknown-field tolerance. Peeking at the op skips large inline HTML bodies.
use crate::{CellSize, SurfaceAnchoring, SurfaceMountLayout, SurfaceUpdateSpec};
use orzma_vt::prelude::{InstanceId, PlacementSize};
use orzma_webview_host::protocol::ClientMsg;
use serde::{Deserialize, Deserializer, Serialize};
use std::borrow::Cow;

#[derive(Deserialize)]
struct OpPeek<'a> {
    #[serde(borrow)]
    op: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    instance: serde_json::Value,
    #[serde(default, rename = "reqId")]
    req_id: serde_json::Value,
}

#[derive(Serialize)]
pub(super) struct LazttyResult {
    op: &'static str,
    pub instance: String,
    #[serde(rename = "reqId", skip_serializing_if = "Option::is_none")]
    req_id: Option<String>,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl LazttyResult {
    pub fn encode(mut self, outcome: Result<(), String>) -> serde_json::Result<Vec<u8>> {
        self.ok = outcome.is_ok();
        self.error = outcome.err();
        serde_json::to_vec(&self)
    }
}

pub(super) enum Request {
    Legacy(ClientMsg),
    Placement(LazttyResult, Result<Action, &'static str>),
}

pub(super) enum Action {
    Mount(CellSize, SurfaceMountLayout),
    Update(SurfaceUpdateSpec),
}

impl Request {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let op = match serde_json::from_slice::<OpPeek>(bytes).ok()?.op.as_ref() {
            "laztty.mount" => "laztty.mount_result",
            "laztty.update" => "laztty.update_result",
            _ => return serde_json::from_slice(bytes).ok().map(Self::Legacy),
        };
        let header = serde_json::from_slice::<Header>(bytes).ok();
        let instance = header
            .as_ref()
            .and_then(|h| h.instance.as_str())
            .unwrap_or_default()
            .to_owned();
        let req_id = header
            .as_ref()
            .and_then(|h| h.req_id.as_str())
            .filter(|s| s.len() <= 128)
            .map(str::to_owned);
        let action = if op == "laztty.mount_result" {
            serde_json::from_slice::<LazttyMount>(bytes)
                .map_err(|_| INVALID)
                .and_then(LazttyMount::validate)
        } else {
            serde_json::from_slice::<LazttyUpdate>(bytes)
                .map_err(|_| INVALID)
                .and_then(LazttyUpdate::validate)
        };
        Some(Self::Placement(
            LazttyResult {
                op,
                instance,
                req_id,
                ok: false,
                error: None,
            },
            action,
        ))
    }
}

const INVALID: &str = "invalid_request";

fn validate(instance: &str, req_id: Option<String>) -> Result<(), &'static str> {
    if req_id.is_some_and(|id| id.len() > 128) {
        return Err(INVALID);
    }
    instance
        .parse::<InstanceId>()
        .map(|_| ())
        .map_err(|_| "malformed_instance")
}

// Omitted means default. JSON null is not an alternative spelling of omitted.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    row: u16,
    col: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relative {
    instance: String,
    row: i16,
    col: i16,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Offset {
    x: u16,
    y: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LazttyMount {
    #[serde(rename = "op")]
    _op: String,
    instance: String,
    rows: u16,
    cols: u16,
    #[serde(default, deserialize_with = "present")]
    at: Option<Position>,
    #[serde(default, deserialize_with = "present")]
    viewport: Option<Position>,
    #[serde(default, deserialize_with = "present")]
    relative_to: Option<Relative>,
    #[serde(default, deserialize_with = "present")]
    zindex: Option<i32>,
    #[serde(default)]
    offset: Offset,
    #[serde(default, deserialize_with = "present")]
    interactive: Option<bool>,
    #[serde(default, rename = "reqId", deserialize_with = "present")]
    req_id: Option<String>,
}

impl LazttyMount {
    fn validate(self) -> Result<Action, &'static str> {
        validate(&self.instance, self.req_id)?;
        let anchoring = match (self.at, self.viewport, self.relative_to) {
            (Some(Position { row, col }), None, None) => SurfaceAnchoring::At { row, col },
            (None, Some(Position { row, col }), None) => SurfaceAnchoring::Viewport { row, col },
            (None, None, Some(Relative { instance, row, col })) => {
                validate(&instance, None)?;
                SurfaceAnchoring::RelativeTo { instance, row, col }
            }
            _ => return Err(INVALID),
        };
        if !(1..=PlacementSize::MAX_ROWS).contains(&self.rows)
            || !(1..=PlacementSize::MAX_COLS).contains(&self.cols)
        {
            return Err("size_out_of_range");
        }
        Ok(Action::Mount(
            CellSize {
                rows: self.rows,
                cols: self.cols,
            },
            SurfaceMountLayout {
                anchoring,
                zindex: self.zindex.unwrap_or(-1),
                offset: (self.offset.x, self.offset.y),
                interactive: self.interactive,
            },
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LazttyUpdate {
    #[serde(rename = "op")]
    _op: String,
    instance: String,
    #[serde(default, deserialize_with = "present")]
    zindex: Option<i32>,
    #[serde(default, deserialize_with = "present")]
    offset: Option<Offset>,
    #[serde(default, deserialize_with = "present")]
    interactive: Option<bool>,
    #[serde(default, rename = "reqId", deserialize_with = "present")]
    req_id: Option<String>,
}

impl LazttyUpdate {
    fn validate(self) -> Result<Action, &'static str> {
        validate(&self.instance, self.req_id)?;
        let update = SurfaceUpdateSpec {
            zindex: self.zindex,
            offset: self.offset.map(|o| (o.x, o.y)),
            interactive: self.interactive,
        };
        if update == SurfaceUpdateSpec::default() {
            return Err(INVALID);
        }
        Ok(Action::Update(update))
    }
}
