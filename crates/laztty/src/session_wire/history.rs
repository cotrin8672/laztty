use laztty_terminal_api::{CopyCommand, Rgb, SelectionHit};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub enum HistoryAction {
    Select(SelectionHit),
    Copy,
    CopyOrInterrupt,
    ClearScrollback,
    CopyMode {
        command: CopyCommand,
        repeats: u16,
        target: Option<char>,
    },
    Yank,
    Search {
        foreground: Option<Rgb>,
        background: Option<Rgb>,
    },
    Append(String),
    Backspace(u16),
    Cycle,
    ClearQuery,
    Step {
        newer: bool,
        page: bool,
    },
    Close,
}

impl HistoryAction {
    /// Windows reports a repeat count per key, while the wire uses a bounded count.
    #[cfg(feature = "client")]
    pub fn copy_mode(command: CopyCommand, repeats: usize) -> Self {
        Self::CopyMode {
            command,
            repeats: repeats.try_into().unwrap_or(u16::MAX),
            target: None,
        }
    }

    #[cfg(feature = "client")]
    pub fn jump_target(target: char) -> Self {
        Self::CopyMode {
            command: CopyCommand::CancelJump,
            repeats: 1,
            target: Some(target),
        }
    }
}
