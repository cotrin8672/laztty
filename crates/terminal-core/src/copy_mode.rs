#![forbid(unsafe_code)]

use crate::TerminalSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CopyMotion {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    FirstOccupied,
    High,
    Middle,
    Low,
    SemanticLeft,
    SemanticRight,
    SemanticLeftEnd,
    SemanticRightEnd,
    WordLeft,
    WordRight,
    WordLeftEnd,
    WordRightEnd,
    Bracket,
    ParagraphUp,
    ParagraphDown,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum CopyCommand {
    Start,
    Close,
    Motion(CopyMotion),
    StartOfLine,
    EndOfContent,
    NextLine,
    HistoryTop,
    HistoryBottom,
    // Signed half-pages. Two half-pages move one full viewport.
    Page(i8),
    CellSelection,
    LineSelection,
    BlockSelection,
    StartJump { forward: bool, before: bool },
    CancelJump,
    RepeatJump { reverse: bool },
    OtherEnd { horizontal: bool },
}

impl TerminalSession {
    pub fn copy_jump_pending(&self) -> bool {
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .copy_jump_pending()
    }

    pub fn copy_jump_target(&self, target: char) -> bool {
        let handled = self
            .shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .copy_jump_target(target);
        if handled {
            self.shared.dirty();
        }
        handled
    }

    pub fn copy_command(&self, command: CopyCommand) {
        let mut screen = self.shared.screen.lock().unwrap();
        if matches!(command, CopyCommand::Start | CopyCommand::Close) {
            screen.scroll_fraction = 0.0;
        }
        screen.ghostty.copy_command(command);
        drop(screen);
        self.shared.dirty();
    }
}
