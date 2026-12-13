use laztty_core::{CopyCommand, Rgb, SelectionHit};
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
