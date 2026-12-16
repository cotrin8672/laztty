//! Authenticated IPC for local panes and their inline surfaces.
#![forbid(unsafe_code)]
#![warn(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
#![cfg_attr(not(test), warn(clippy::indexing_slicing, clippy::unwrap_used))]

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
mod control;
#[cfg(windows)]
mod ext;
#[cfg(any(windows, test))]
#[warn(clippy::arithmetic_side_effects)]
mod framing;
#[cfg(windows)]
mod placement_ready;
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
pub use orzma_vt::prelude::PlacementSize;
#[cfg(windows)]
pub use placement_ready::{AcceptedPlacement, PlacementReady};
#[cfg(windows)]
pub use server::{AnchorReady, ServerEvent, SurfaceServer, shared_runtime};

pub const ORZMA_SOCK_ENV: &str = "ORZMA_SOCK";
pub const ORZMA_TOKEN_ENV: &str = "ORZMA_TOKEN";
pub const LAZTTY_ORZMA_EXT_ENV: &str = "LAZTTY_ORZMA_EXT";
pub const LAZTTY_ORZMA_EXT_SOCK_ENV: &str = "LAZTTY_ORZMA_EXT_SOCK";
pub const PANE_IPC_ENV: [&str; 6] = [
    ORZMA_SOCK_ENV,
    ORZMA_TOKEN_ENV,
    LAZTTY_ORZMA_EXT_ENV,
    LAZTTY_ORZMA_EXT_SOCK_ENV,
    // Scrub stale inherited credentials from pre-migration shells.
    "LAZTTY_SURFACE_PIPE",
    "LAZTTY_SURFACE_TOKEN",
];
pub const MAX_EVENT: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceAnchoring {
    At {
        row: u16,
        col: u16,
    },
    Viewport {
        row: u16,
        col: u16,
    },
    RelativeTo {
        instance: String,
        row: i16,
        col: i16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceMountLayout {
    pub anchoring: SurfaceAnchoring,
    pub zindex: i32,
    pub offset: (u16, u16),
    pub interactive: Option<bool>,
}

impl SurfaceMountLayout {
    pub fn at(row: u16, col: u16) -> Self {
        Self {
            anchoring: SurfaceAnchoring::At { row, col },
            zindex: -1,
            offset: (0, 0),
            interactive: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceUpdateSpec {
    pub zindex: Option<i32>,
    pub offset: Option<(u16, u16)>,
    pub interactive: Option<bool>,
}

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
