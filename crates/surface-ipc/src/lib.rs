//! One authenticated, local viewport surface per client connection.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(windows)]
mod security;
#[cfg(windows)]
mod server;
#[cfg(windows)]
pub use server::{Responder, ServerEvent, SurfaceServer};

pub const PIPE_ENV: &str = "LAZTTY_SURFACE_PIPE";
pub const TOKEN_ENV: &str = "LAZTTY_SURFACE_TOKEN";
pub const PIPE_PREFIX: &str = r"\\.\pipe\laztty-surface-";
pub const MAX_EVENT: usize = 64 * 1024;
pub const MAX_OPEN_LINE: usize = 256 * 1024;
// Version 1 used inline HTML. Fail the handshake when a stale executable
// would otherwise interpret a file path as HTML.
pub const PROTOCOL_VERSION: u8 = 2;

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
    pub rect: CellRect,
}

impl Open {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.v == PROTOCOL_VERSION && self.op == "open",
            "expected version {PROTOCOL_VERSION} open request"
        );
        self.rect.validate()?;
        ensure!(
            self.html.is_absolute(),
            "expected an absolute HTML file path"
        );
        Ok(())
    }
}
