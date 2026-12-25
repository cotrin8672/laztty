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
pub use link::{underline_link, web_address};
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
