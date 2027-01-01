//! Values exchanged with the terminal engine. No native PTY, VT or window system.
#![forbid(unsafe_code)]

mod dnd;
mod input;
mod link;
mod physical_key;
#[cfg(test)]
mod tests;
pub use dnd::{DndBytes, DndEvent, DndInput, DndKey, KittyDropPosition, KittyDropStatus};
pub use input::{CopyCommand, CopyMotion, SelectionGesture, SelectionHit, SelectionKind};
pub use input::{
    Key, KeyAction, KeyModifiers, Modifiers, MouseButton, MouseEvent, MousePixels, PhysicalKeyEvent,
};
pub use laztty_display::*;
pub use link::{file_link_path, link_address, underline_link, web_address};
pub use physical_key::PhysicalKey;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const DEFAULT_HISTORY_LINES: u32 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalSettings {
    pub history_lines: u32,
    pub word_separators: Option<String>,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            history_lines: DEFAULT_HISTORY_LINES,
            word_separators: None,
        }
    }
}

impl TerminalSettings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=1_000_000).contains(&self.history_lines),
            "history.lines must be between 1 and 1000000"
        );
        if let Some(separators) = &self.word_separators {
            ensure!(
                !separators.contains('\0') && (1..=256).contains(&separators.chars().count()),
                "selection.wordSeparators must contain 1 to 256 non-NUL characters"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct KittyGraphicsOptions {
    pub image_storage_mib: u16,
    pub allow_local_media: bool,
}

impl Default for KittyGraphicsOptions {
    fn default() -> Self {
        Self {
            image_storage_mib: 64,
            allow_local_media: false,
        }
    }
}

impl KittyGraphicsOptions {
    pub fn validate(self) -> Result<()> {
        ensure!(
            (1..=256).contains(&self.image_storage_mib),
            "kitty_graphics.image_storage_mib must be between 1 and 256"
        );
        Ok(())
    }

    pub fn for_local_pty(mut self, local: bool) -> Self {
        self.allow_local_media &= local;
        self
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEvent {
    /// Plain text from an OSC 9 or OSC 777 notification, not a shell command.
    DesktopNotification { title: String, body: String },
    /// An accepted OSC 1337 SetUserVar, including assignments of the same value.
    UserVarSet { name: String, value: String },
    /// A reported OSC 133 exit code after the shell started command output.
    CommandFinished { exit_code: i32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorOutput {
    #[default]
    Auto,
    Always,
    Never,
}

/// Set only by the session server for an eligible local PTY.
pub const RESUME_TOKEN_ENV: &str = "OSC7577_TOKEN";

/// The built-in dark colors. The config defaults, the terminal before a
/// config arrives and the placeholder panes all read them from here, so they
/// cannot drift apart.
// Inline so that coverage measures it with the rest of the crate; the file
// alone has no executable lines.
pub mod default_colors {
    use crate::Rgb;

    // A macro rather than a `const fn`: the values are only ever computed at
    // compile time, and a function body would show up as never-run code.
    macro_rules! rgb {
        ($n:expr) => {{
            let n: u32 = $n;
            Rgb {
                r: (n >> 16) as u8,
                g: (n >> 8) as u8,
                b: n as u8,
            }
        }};
    }

    pub const FOREGROUND: Rgb = rgb!(0xffffff);
    pub const BACKGROUND: Rgb = rgb!(0x16181a);
    /// The 16 ANSI colors: the normal eight, then the bright eight. The bright
    /// colors repeat the normal ones except black, which must stay readable.
    pub const ANSI: [Rgb; 16] = {
        const NORMAL: [u32; 8] = [
            0x16181a, 0xff6e5e, 0x5eff6c, 0xf1ff5e, 0x5ea1ff, 0xbd5eff, 0x5ef1ff, 0xffffff,
        ];
        let mut ansi = [rgb!(0); 16];
        let mut i = 0;
        while i < 8 {
            ansi[i] = rgb!(NORMAL[i]);
            ansi[i + 8] = rgb!(NORMAL[i]);
            i += 1;
        }
        ansi[8] = rgb!(0x3c4048);
        ansi
    };
    pub const CURSOR: Rgb = rgb!(0xffffff);
    pub const CURSOR_TEXT: Rgb = rgb!(0x16181a);
    pub const CURSOR_BORDER: Rgb = rgb!(0xffffff);
    pub const SELECTION_FOREGROUND: Rgb = rgb!(0xffffff);
    pub const SELECTION_BACKGROUND: Rgb = rgb!(0x3c4048);
    pub const SPLIT: Rgb = rgb!(0x7b8496);
    pub const COMPOSE_CURSOR: Rgb = rgb!(0xffbd5e);
}
