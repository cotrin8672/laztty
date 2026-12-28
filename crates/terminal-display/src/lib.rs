//! Terminal snapshots shared by capture, transport and rendering.
//! No native terminal state, PTY, GPU or platform handles cross this boundary.
#![forbid(unsafe_code)]

mod frame;
mod row_delta;
pub use row_delta::RowDelta;
mod user_vars;
mod webview;

pub use frame::{
    Cell, Cursor, ExtraCursor, Frame, MAX_EXTRA_CURSORS, MAX_FRAME_IMAGE_BYTES, PrecedingRow,
    SizedText, SizedTextClip, Underline,
};
use serde::{Deserialize, Serialize};
pub use smol_str::SmolStr;
use std::{ops::Mul, sync::Arc};
pub use user_vars::UserVars;
pub use webview::{InlineTicket, WebviewPlacement};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Mul<f32> for Rgb {
    type Output = Self;

    fn mul(self, scale: f32) -> Self {
        #[expect(
            clippy::cast_sign_loss,
            reason = "channel result is clamped to 0..=255"
        )]
        let channel = |value| (f32::from(value) * scale).clamp(0.0, 255.0) as u8;
        Self {
            r: channel(self.r),
            g: channel(self.g),
            b: channel(self.b),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Image {
    pub id: u32,
    /// A globally unique generation of this image's contents from Ghostty.
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Packed rows of straight RGBA pixels, starting at the top left.
    pub rgba: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
}

#[derive(Clone, Debug)]
pub struct ImagePlacement {
    pub image: Image,
    pub layer: ImageLayer,
    pub z: i32,
    /// Top-left cell relative to the viewport. An image may start offscreen.
    pub col: i32,
    pub row: i32,
    /// X/Y offset from that cell's origin in physical pixels.
    pub offset: [u32; 2],
    /// Destination width and height in physical pixels.
    pub size: [u32; 2],
    /// Source x, y, width and height in image pixels.
    pub source: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnderlineStyle {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
    pub alternate_scroll: bool,
    pub focus_reporting: bool,
    pub mouse_reporting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressState {
    Normal,
    Error,
    Indeterminate,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalProgress {
    pub state: ProgressState,
    /// Percentage from 0 to 100, when known and determinate.
    pub percent: Option<u8>,
}

#[cfg(test)]
mod tests;
