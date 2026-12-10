//! Authenticated IPC for local panes and their inline surfaces.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(windows)]
mod control;
#[cfg(windows)]
mod demo_mode;
#[cfg(windows)]
mod security;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod socket;
#[cfg(windows)]
pub mod windows_security;
#[cfg(windows)]
pub use control::{
    ForwardChord, MountId, MountSpec, Navigation, PageOutcome, SocketHost, WebviewAsset,
    WebviewCommand, WebviewEvent,
};
#[cfg(windows)]
pub use demo_mode::DemoMode;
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u8,
    pub op: String,
    pub token: String,
}

#[derive(Serialize, Deserialize)]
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
