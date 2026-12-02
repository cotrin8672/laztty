use super::{Screen, TerminalSession};
pub use alacritty_terminal::vi_mode::ViMotion as CopyMotion;
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    term::{TermMode, cell::LineLength},
};

#[derive(Clone, Copy)]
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
}

impl Screen {
    fn copy_command(&mut self, command: CopyCommand) {
        use CopyCommand::*;
        let term = &mut self.term;
        let active = term.mode().contains(TermMode::VI);
        let point = term.vi_mode_cursor.point;
        match command {
            Start if !active => {
                term.selection = None;
                term.toggle_vi_mode();
            }
            Start => (),
            _ if !active => (),
            Close => {
                term.selection = None;
                term.toggle_vi_mode();
                term.scroll_display(Scroll::Bottom);
            }
            Motion(motion) => term.vi_motion(motion),
            CellSelection | LineSelection | BlockSelection => {
                let kind = match command {
                    LineSelection => SelectionType::Lines,
                    BlockSelection => SelectionType::Block,
                    _ => SelectionType::Simple,
                };
                if term.selection.as_ref().is_some_and(|s| s.ty == kind) {
                    term.selection = None;
                } else {
                    let selection = term
                        .selection
                        .get_or_insert_with(|| Selection::new(kind, point, Side::Left));
                    selection.ty = kind;
                    selection.include_all();
                }
            }
            HistoryTop => term.vi_goto_point(Point::new(term.topmost_line(), point.column)),
            HistoryBottom => term.vi_goto_point(Point::new(term.bottommost_line(), point.column)),
            Page(half_pages) => {
                let distance = term.screen_lines() as i32 * i32::from(half_pages) / 2;
                let line =
                    (point.line + distance).clamp(term.topmost_line(), term.bottommost_line());
                term.scroll_display(Scroll::Delta(-distance));
                term.vi_goto_point(Point::new(line, point.column));
            }
            StartOfLine => term.vi_goto_point(Point::new(point.line, Column(0))),
            EndOfContent => {
                let column = term.grid()[point.line].line_length().0.saturating_sub(1);
                term.vi_goto_point(Point::new(point.line, Column(column)));
            }
            NextLine => {
                let line = (point.line + 1i32).min(term.bottommost_line());
                term.vi_goto_point(Point::new(line, Column(0)));
            }
        }
    }
}

impl TerminalSession {
    pub fn copy_command(&self, command: CopyCommand) {
        self.shared.screen.lock().unwrap().copy_command(command);
        self.shared.dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;
    use CopyCommand::*;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn keyboard_selection_tracks_history_and_restores_hidden_shell_cursor() {
        let mut s = Screen::new(Size::new(12, 3).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut s,
            "a界bc\r\n01234\r\nthird\r\nfourth\r\nprompt\x1b[?25l".as_bytes(),
        );
        let original = s.frame().input_position;
        s.copy_command(Start);
        s.copy_command(HistoryTop);
        s.copy_command(StartOfLine);
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(CellSelection);
        assert_eq!(s.selected_text().as_deref(), Some("界"));
        s.copy_command(Motion(CopyMotion::Right));
        assert_eq!(s.selected_text().as_deref(), Some("界b"));
        s.copy_command(BlockSelection);
        s.copy_command(Motion(CopyMotion::Down));
        assert_eq!(s.selected_text().as_deref(), Some("界b\r\n123"));
        s.copy_command(LineSelection);
        assert_eq!(s.selected_text().as_deref(), Some("a界bc\r\n01234\r\n"));
        assert!(s.frame().cursor.is_some());
        s.copy_command(Close);
        let frame = s.frame();
        assert!(frame.selection.is_empty() && frame.cursor.is_none());
        assert_eq!(frame.scroll_offset, 0);
        assert_eq!(frame.input_position, original);
    }
}
