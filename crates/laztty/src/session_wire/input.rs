use super::ProgramAction;
use laztty_session::{Direction, SshHost};
#[cfg(feature = "server")]
use laztty_terminal_api::PhysicalKey;
use laztty_terminal_api::{
    DndInput, Key, KeyAction, KeyModifiers, Modifiers, MouseEvent, MousePixels, PhysicalKeyEvent,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub enum Command {
    /// Explicit paste from the local Windows logon, only in a focused view.
    PasteClipboard,
    Reload(Box<super::Reload>),
    Resize {
        grid: (u16, u16),
        cell_px: (u32, u32),
    },
    Input {
        pane: u64,
        input: Input,
        /// Deliver to the view's current selection. The sender sets this while
        /// its own selection change has not reached a presented scene yet.
        /// `pane` remains the presented target for peers without this field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        follow_selection: bool,
    },
    FocusPane(u64),
    /// Discard the pending candidate after confirmation and open a local shell.
    UseShell(u64),
    InspectProgram(u64),
    DecideProgram {
        id: u64,
        action: ProgramAction,
    },
    FocusDirection(Direction),
    FocusTab(usize),
    /// Select a tab by its stable ID. The server resolves the ID, so the
    /// command needs no layout and cannot land on another tab after a tab
    /// before it closes.
    FocusTabById(u64),
    RelativeTab(i32),
    NewTab,
    OpenSsh(SshHost),
    Split(Direction),
    Open {
        split: Option<Direction>,
        argv: Vec<String>,
        cwd: Option<String>,
    },
    Adjust {
        direction: Direction,
        cells: i32,
    },
    /// Move the divider beside `pane` by `cells` toward `direction`. Sent only
    /// to servers with `FEATURE_ADJUST_PANE`.
    AdjustPane {
        pane: u64,
        direction: Direction,
        cells: i32,
    },
    ClosePane(u64),
    CloseTab {
        pane: u64,
    },
    /// Close a tab by its stable ID, including tabs other than the visible one.
    CloseTabById(u64),
    TakeSize,
    History {
        pane: u64,
        action: super::HistoryAction,
    },
    CopyOutput {
        pane: u64,
        col: u16,
        row: i32,
        scroll_offset: u32,
        screen_revision: u64,
    },
    /// A native drag and drop request. Sent only to servers with `FEATURE_KITTY_DND`.
    KittyDnd {
        pane: u64,
        input: DndInput,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fallback_paths: Vec<PathBuf>,
    },
    /// Stop waiting for this pane's shell without changing the selected pane.
    CancelPreparation(u64),
}

impl Command {
    pub fn is_program_resume(&self) -> bool {
        matches!(
            self,
            Self::UseShell(_)
                | Self::InspectProgram(_)
                | Self::DecideProgram { .. }
                | Self::CancelPreparation(_)
        )
    }

    fn selects_program_pane(&self) -> bool {
        // A dismissed prompt must be releasable even after its layout is gone.
        matches!(
            self,
            Self::UseShell(_)
                | Self::InspectProgram(_)
                | Self::DecideProgram {
                    action: ProgramAction::Resume | ProgramAction::Automatic | ProgramAction::Shell,
                    ..
                }
        )
    }

    pub fn needs_layout(&self) -> bool {
        self.selects_program_pane()
            || matches!(
                self,
                Self::Input {
                    input: Input::Mouse { .. },
                    ..
                } | Self::CancelPreparation(_)
                    | Self::CopyOutput { .. }
                    | Self::History {
                        action: super::HistoryAction::Select(_),
                        ..
                    }
                    | Self::NewTab
                    | Self::OpenSsh(_)
                    | Self::Split(_)
                    | Self::Open { .. }
                    | Self::Adjust { .. }
                    | Self::AdjustPane { .. }
                    | Self::FocusTab(_)
                    | Self::RelativeTab(_)
                    | Self::FocusDirection(_)
                    | Self::CloseTab { .. }
                    | Self::CloseTabById(_)
                    | Self::ClosePane(_)
            )
    }

    /// Whether the command can move the sending view to another pane.
    #[cfg(feature = "client")]
    pub fn changes_selection(&self) -> bool {
        self.selects_program_pane()
            || matches!(
                self,
                Self::FocusPane(_)
                    | Self::FocusDirection(_)
                    | Self::FocusTab(_)
                    | Self::FocusTabById(_)
                    | Self::RelativeTab(_)
                    | Self::NewTab
                    | Self::OpenSsh(_)
                    | Self::Split(_)
                    | Self::Open { .. }
                    | Self::ClosePane(_)
                    | Self::CloseTab { .. }
                    | Self::CloseTabById(_)
            )
    }
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Text(String),
    CommitCharacters(String),
    ImeCommit(String),
    Paste(String),
    Key(Key, Modifiers),
    Physical {
        event: Physical,
        legacy: Option<Key>,
        mods: Modifiers,
    },
    Mouse {
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: MousePixels,
    },
    Focus(bool),
    Scroll(i32),
    ScrollByPrompt(i16),
}

#[derive(Serialize, Deserialize)]
pub struct Physical {
    pub key: u32,
    pub action: KeyAction,
    pub modifiers: KeyModifiers,
    pub consumed_modifiers: KeyModifiers,
    pub unshifted: Option<char>,
    pub text: Option<String>,
    pub composing: bool,
    /// Preserve the raw interrupt fallback when Kitty keyboard mode is off,
    /// including for Windows applications using Win32 input mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_interrupt: bool,
}

impl Physical {
    #[cfg(feature = "server")]
    pub fn event(&self) -> PhysicalKeyEvent<'_> {
        PhysicalKeyEvent {
            key: PhysicalKey::from_code(self.key),
            action: self.action,
            modifiers: self.modifiers,
            consumed_modifiers: self.consumed_modifiers,
            unshifted: self.unshifted,
            text: self.text.as_deref(),
            composing: self.composing,
        }
    }
}

impl From<PhysicalKeyEvent<'_>> for Physical {
    fn from(event: PhysicalKeyEvent<'_>) -> Self {
        Self {
            key: event.key.code(),
            action: event.action,
            modifiers: event.modifiers,
            consumed_modifiers: event.consumed_modifiers,
            unshifted: event.unshifted,
            text: event.text.map(str::to_owned),
            composing: event.composing,
            legacy_interrupt: false,
        }
    }
}
