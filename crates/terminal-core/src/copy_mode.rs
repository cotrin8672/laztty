#![forbid(unsafe_code)]

use crate::{Cursor, Scroll, TerminalSession};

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
        let mut screen = self.shared.screen.lock().unwrap();
        let before = screen.ghostty.scroll_offset();
        let handled = screen.ghostty.copy_jump_target(target);
        if screen.ghostty.scroll_offset() != before {
            screen.scroll_fraction = 0.;
        }
        drop(screen);
        if handled {
            self.shared.dirty();
        }
        handled
    }

    pub fn copy_command(&self, command: CopyCommand) {
        let mut screen = self.shared.screen.lock().unwrap();
        let before = screen.ghostty.scroll_offset();
        screen.ghostty.copy_command(command);
        if matches!(command, CopyCommand::Start | CopyCommand::Close)
            || screen.ghostty.scroll_offset() != before
        {
            screen.scroll_fraction = 0.;
        }
        drop(screen);
        self.shared.dirty();
    }

    /// Move the copy caret, retaining the displayed viewport when a key reveals a new row.
    /// The caller then scrolls the returned distance with the caret pinned to its edge cell.
    pub fn move_copy_for_scroll_animation(
        &self,
        motion: CopyMotion,
        repeats: usize,
    ) -> Option<(f64, Cursor)> {
        let mut screen = self.shared.screen.lock().unwrap();
        let before = screen.ghostty.scroll_offset();
        for _ in 0..repeats {
            screen.ghostty.copy_command(CopyCommand::Motion(motion));
        }
        let goal = screen.ghostty.scroll_offset();
        let shift = if before == goal {
            None
        } else if let Ok(restore) = i32::try_from(before as i64 - goal as i64)
            && let Some(edge) = screen.ghostty.copy_cursor(None, false).0
        {
            screen.ghostty.scroll(Scroll::Delta(restore));
            screen.normalize_scroll_fraction();
            let offset = screen.ghostty.scroll_offset() as f64 + screen.scroll_fraction;
            Some((goal as f64 - offset, edge))
        } else {
            screen.scroll_fraction = 0.;
            None
        };
        drop(screen);
        self.shared.dirty();
        shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Shared, Size};
    use std::sync::{Arc, Mutex, mpsc};

    fn history() -> TerminalSession {
        let mut screen = Screen::new(Size::new(8, 3).unwrap()).unwrap();
        screen.write_output(b"A\r\nB\r\nC\r\nD\r\nE\r\nF\r\nG");
        let session = TerminalSession {
            #[cfg(windows)]
            interrupt: None,
            shared: Arc::new(Shared {
                screen: Mutex::new(screen),
                notify: Box::new(|_| {}),
                pending: Default::default(),
                output_interval_ns: Default::default(),
                input_revision: Default::default(),
                ended: Default::default(),
            }),
            master: Default::default(),
            writer: mpsc::channel().0,
            killer: Default::default(),
        };
        session.scroll(2);
        session.copy_command(CopyCommand::Start);
        session
    }

    #[test]
    fn a_copy_step_past_either_edge_keeps_the_display_until_its_scroll_step() {
        let session = history();
        let before = session.frame_with_overscan(true);
        assert_eq!(before.scroll_offset, 2);
        assert_eq!(before.cells[0].text, "C");
        assert_eq!(before.cursor.unwrap().row, 0);
        session.copy_command(CopyCommand::CellSelection);

        let (distance, edge) = session
            .move_copy_for_scroll_animation(CopyMotion::Up, 1)
            .unwrap();
        assert_eq!((distance, edge.row), (1., 0));
        assert_eq!(session.frame_with_overscan(true).cells[0].text, "C");
        assert!(session.scroll_precise_for_frame(0.5));
        let moving = session.frame_with_overscan(true);
        assert_eq!((moving.scroll_offset, moving.scroll_fraction), (2, 0.5));
        let preceding = moving.preceding.unwrap();
        assert_eq!(preceding.cells[0].text, "B");
        assert!(!preceding.selection.is_empty());
        assert!(!moving.selection.is_empty());
        assert!(session.scroll_precise_for_frame(0.5));
        let settled = session.frame_with_overscan(true);
        assert_eq!(settled.scroll_offset, 3);
        assert_eq!(settled.cells[0].text, "B");
        assert_eq!(settled.cursor.unwrap().row, 0);
        assert!(!settled.selection.is_empty());

        assert!(
            session
                .move_copy_for_scroll_animation(CopyMotion::Down, 2)
                .is_none()
        );
        let (distance, edge) = session
            .move_copy_for_scroll_animation(CopyMotion::Down, 1)
            .unwrap();
        assert_eq!((distance, edge.row), (-1., 2));
        assert_eq!(session.frame_with_overscan(true).cells[0].text, "B");
        assert!(session.scroll_precise_for_frame(distance));
        let settled = session.frame_with_overscan(true);
        assert_eq!(settled.cells[0].text, "C");
        assert_eq!(settled.cursor.unwrap().row, 2);
    }

    #[test]
    fn copy_caret_follows_its_row_into_fractional_overscan_and_back() {
        let session = history();
        assert!(session.scroll_precise_for_frame(-0.5));
        let frame = session.frame_with_overscan(true);
        assert!(frame.cursor.is_none());
        let preceding = frame.preceding.unwrap();
        assert_eq!(preceding.cells[0].text, "C");
        assert_eq!(preceding.cursor.unwrap().row, 0);

        assert!(session.scroll_precise_for_frame(0.5));
        let frame = session.frame_with_overscan(true);
        assert!(frame.preceding.is_none());
        assert_eq!(frame.cells[0].text, "C");
        assert_eq!(frame.cursor.unwrap().row, 0);
    }
}
