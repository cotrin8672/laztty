use super::{Screen, TerminalSession};
pub use alacritty_terminal::vi_mode::ViMotion as CopyMotion;
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Column, Direction, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{
        TermMode,
        cell::{Flags, LineLength},
    },
};

#[derive(Clone, Copy)]
struct Jump {
    forward: bool,
    before: bool,
    target: char,
}

#[derive(Default)]
pub(super) struct CopyState {
    pending_jump: Option<(bool, bool)>,
    last_jump: Option<Jump>,
    anchor: Option<Point>,
    cursor: Option<Point>,
    selection_top: Option<Line>,
}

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
    StartJump { forward: bool, before: bool },
    CancelJump,
    RepeatJump { reverse: bool },
    OtherEnd { horizontal: bool },
}

impl Screen {
    fn sync_copy_anchor(&mut self) {
        if let Some(anchor) = &mut self.copy_state.anchor
            && let Some(mut cursor) = self.copy_state.cursor
            && let Some(previous) = self.copy_state.selection_top
            && let Some(range) = self
                .term
                .selection
                .as_ref()
                .and_then(|s| s.to_range(&self.term))
        {
            // Selection owns scroll tracking; retain exact cursor/anchor cells within a line selection.
            let delta = range.start.line.0 - previous.0;
            anchor.line = (anchor.line + delta).clamp(range.start.line, range.end.line);
            if delta != 0 {
                cursor.line = (cursor.line + delta).clamp(range.start.line, range.end.line);
                self.term.vi_goto_point(cursor);
            }
        }
    }

    fn remember_copy_anchor(&mut self) {
        self.copy_state.cursor = self
            .term
            .mode()
            .contains(TermMode::VI)
            .then_some(self.term.vi_mode_cursor.point);
        self.copy_state.selection_top = self
            .term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term))
            .map(|range| range.start.line);
    }

    fn copy_jump(&mut self, jump: Jump, repeat: bool) {
        self.sync_copy_anchor();
        let term = &mut self.term;
        let origin = term.vi_mode_cursor.point;
        let mut from = origin;
        if jump.before && repeat {
            from.column = Column(if jump.forward {
                from.column.0.saturating_add(1).min(term.last_column().0)
            } else {
                from.column.0.saturating_sub(1)
            });
        }
        let needle = jump.target.to_string();
        let found = loop {
            let found = if jump.forward {
                term.inline_search_right(from, &needle)
            } else {
                term.inline_search_left(from, &needle)
            };
            let Ok(found) = found else { return };
            // WezTerm's f/F/t/T search the current displayed row, not a wrapped line.
            if found.line != origin.line {
                return;
            }
            if term.grid()[found]
                .zerowidth()
                .is_none_or(|tail| tail.is_empty())
            {
                break found;
            }
            // The whole visible cell must equal the one-character target.
            from = found;
        };
        let mut destination = found;
        if jump.before {
            destination.column = Column(if jump.forward {
                found.column.0.saturating_sub(1)
            } else {
                term.expand_wide(found, Direction::Right)
                    .column
                    .0
                    .saturating_add(1)
                    .min(term.last_column().0)
            });
            if term.grid()[destination]
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
            {
                destination.column.0 = destination.column.0.saturating_sub(1);
            }
        }
        term.vi_goto_point(destination);
        self.remember_copy_anchor();
    }

    fn copy_jump_target(&mut self, target: char) -> bool {
        let Some((forward, before)) = self.copy_state.pending_jump.take() else {
            return false;
        };
        if self.term.mode().contains(TermMode::VI) {
            let jump = Jump {
                forward,
                before,
                target,
            };
            self.copy_state.last_jump = Some(jump);
            self.copy_jump(jump, false);
        }
        true
    }

    fn copy_command(&mut self, command: CopyCommand) {
        use CopyCommand::*;
        self.sync_copy_anchor();
        let term = &mut self.term;
        let active = term.mode().contains(TermMode::VI);
        let point = term.vi_mode_cursor.point;
        match command {
            Start if !active => {
                self.copy_state = CopyState::default();
                term.selection = None;
                term.toggle_vi_mode();
            }
            Start => (),
            _ if !active => (),
            Close => {
                self.copy_state = CopyState::default();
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
                    self.copy_state.anchor = None;
                } else {
                    if term.selection.is_none() {
                        self.copy_state.anchor = Some(point);
                    }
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
            StartJump { forward, before } => self.copy_state.pending_jump = Some((forward, before)),
            CancelJump => self.copy_state.pending_jump = None,
            RepeatJump { reverse } => {
                if let Some(mut jump) = self.copy_state.last_jump {
                    jump.forward ^= reverse;
                    self.copy_jump(jump, true);
                }
            }
            OtherEnd { horizontal } => {
                if let Some(selection) = &term.selection
                    && let Some(anchor) = self.copy_state.anchor
                {
                    let kind = selection.ty;
                    let (next_anchor, destination) = if horizontal && kind == SelectionType::Block {
                        (
                            Point::new(anchor.line, point.column),
                            Point::new(point.line, anchor.column),
                        )
                    } else {
                        (point, anchor)
                    };
                    let mut selection = Selection::new(kind, next_anchor, Side::Left);
                    selection.update(destination, Side::Right);
                    selection.include_all();
                    self.copy_state.anchor = Some(next_anchor);
                    term.selection = Some(selection);
                    term.vi_goto_point(destination);
                }
            }
        }
        self.remember_copy_anchor();
    }
}

impl TerminalSession {
    pub fn copy_jump_pending(&self) -> bool {
        self.shared
            .screen
            .lock()
            .unwrap()
            .copy_state
            .pending_jump
            .is_some()
    }

    pub fn copy_jump_target(&self, target: char) -> bool {
        let handled = self.shared.screen.lock().unwrap().copy_jump_target(target);
        if handled {
            self.shared.dirty();
        }
        handled
    }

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

    fn screen(cols: u16, text: &str) -> Screen {
        let mut screen = Screen::new(Size::new(cols, 3).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(&mut screen, text.as_bytes());
        screen.copy_command(Start);
        screen.copy_command(HistoryTop);
        screen.copy_command(StartOfLine);
        screen
    }

    fn jump(screen: &mut Screen, target: char, forward: bool, before: bool) {
        screen.copy_command(StartJump { forward, before });
        assert!(screen.copy_jump_target(target));
    }

    #[test]
    fn find_and_till_repeat_skip_the_previous_target_and_reverse_without_changing_direction() {
        let mut s = screen(20, "a-x-b-x-c-x-d");
        jump(&mut s, 'x', true, false);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(2));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(6));
        s.copy_command(RepeatJump { reverse: true });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(2));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(6));
        jump(&mut s, 'x', false, false);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(2));
        s.copy_command(StartOfLine);
        jump(&mut s, 'x', true, true);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(1));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(5));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(9));
        s.copy_command(RepeatJump { reverse: true });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(7));
        s.copy_command(EndOfContent);
        jump(&mut s, 'x', false, true);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(11));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(7));
    }

    #[test]
    fn character_jumps_stay_on_the_displayed_row_and_preserve_wide_graphemes() {
        let mut wrapped = screen(5, "abcdeX");
        let origin = wrapped.term.vi_mode_cursor.point;
        jump(&mut wrapped, 'X', true, false);
        assert_eq!(wrapped.term.vi_mode_cursor.point, origin);
        let mut s = screen(20, "a界b界e\u{301}e");
        jump(&mut s, '界', true, false);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(1));
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(4));
        s.copy_command(StartOfLine);
        jump(&mut s, 'b', true, true);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(1));
        s.copy_command(EndOfContent);
        jump(&mut s, '界', false, true);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(6));
        s.copy_command(StartOfLine);
        jump(&mut s, 'e', true, false);
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(7));
        jump(&mut s, 'e', false, false);
        assert_eq!(
            s.term.vi_mode_cursor.point.column,
            Column(7),
            "base of a combining cluster is not a one-character cell"
        );
    }

    #[test]
    fn other_end_preserves_selection_and_swaps_only_horizontal_block_coordinates() {
        let mut s = screen(12, "0123456789\r\nabcdefghij");
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(CellSelection);
        for _ in 0..3 {
            s.copy_command(Motion(CopyMotion::Right));
        }
        let selected = s.selected_text();
        s.copy_command(OtherEnd { horizontal: false });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(2));
        assert_eq!(s.selected_text(), selected);
        s.copy_command(Motion(CopyMotion::Left));
        assert_eq!(s.selected_text().as_deref(), Some("12345"));
        s.copy_command(OtherEnd { horizontal: true });
        assert_eq!(s.term.vi_mode_cursor.point.column, Column(5));
        s.copy_command(Close);
        s.copy_command(Start);
        s.copy_command(HistoryTop);
        s.copy_command(StartOfLine);
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(BlockSelection);
        s.copy_command(Motion(CopyMotion::Down));
        for _ in 0..3 {
            s.copy_command(Motion(CopyMotion::Right));
        }
        let selected = s.selected_text();
        s.copy_command(OtherEnd { horizontal: true });
        assert_eq!(
            s.term.vi_mode_cursor.point,
            Point::new(alacritty_terminal::index::Line(1), Column(2))
        );
        assert_eq!(s.selected_text(), selected);
        s.copy_command(OtherEnd { horizontal: false });
        assert_eq!(
            s.term.vi_mode_cursor.point,
            Point::new(alacritty_terminal::index::Line(0), Column(5))
        );
        assert_eq!(s.selected_text(), selected);
    }

    #[test]
    fn cancel_and_close_clear_pending_jump_without_leaking_into_another_copy_session() {
        let mut s = screen(12, "a-x-b-x");
        s.copy_command(StartJump {
            forward: true,
            before: false,
        });
        s.copy_command(CancelJump);
        assert!(!s.copy_jump_target('x'));
        jump(&mut s, 'x', true, false);
        s.copy_command(StartJump {
            forward: true,
            before: false,
        });
        s.copy_command(Close);
        s.copy_command(Start);
        let origin = s.term.vi_mode_cursor.point;
        assert!(s.copy_state.pending_jump.is_none());
        s.copy_command(RepeatJump { reverse: false });
        assert_eq!(s.term.vi_mode_cursor.point, origin);
    }

    #[test]
    fn other_end_follows_the_existing_selection_when_new_output_scrolls_it_into_history() {
        let mut s = screen(12, "0123456789\r\nabcdefghij\r\nprompt");
        for _ in 0..2 {
            s.copy_command(Motion(CopyMotion::Right));
        }
        s.copy_command(CellSelection);
        for _ in 0..3 {
            s.copy_command(Motion(CopyMotion::Right));
        }
        let selected = s.selected_text();
        let mut parser: Processor = Processor::new();
        parser.advance(&mut s, b"\r\nnew output");
        s.copy_command(OtherEnd { horizontal: false });
        assert_eq!(
            s.term.vi_mode_cursor.point,
            Point::new(alacritty_terminal::index::Line(-1), Column(2))
        );
        assert_eq!(s.selected_text(), selected);
    }

    #[test]
    fn line_selection_keeps_the_original_cursor_cells_inside_soft_wrapped_bounds() {
        let mut s = screen(5, "abcdeFGHIJ");
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(Motion(CopyMotion::Right));
        s.copy_command(LineSelection);
        s.copy_command(Motion(CopyMotion::Down));
        assert_eq!(s.term.vi_mode_cursor.point, Point::new(Line(1), Column(2)));
        s.copy_command(OtherEnd { horizontal: false });
        assert_eq!(s.term.vi_mode_cursor.point, Point::new(Line(0), Column(2)));
    }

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
