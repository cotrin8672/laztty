use super::*;
use crate::{CopyCommand::*, CopyMotion::*, Size};

fn terminal(cols: u16, text: &str) -> Terminal {
    let mut terminal = Terminal::new(Size::new(cols, 3).unwrap()).unwrap();
    terminal.write(text.as_bytes());
    terminal.copy_command(Start);
    terminal.copy_command(HistoryTop);
    terminal.copy_command(StartOfLine);
    terminal
}

fn position(terminal: &Terminal) -> (u16, u32) {
    let point = terminal
        .copy
        .as_ref()
        .unwrap()
        .cursor
        .point(GridSpace::Screen)
        .unwrap();
    (point.x, point.y)
}

fn jump(terminal: &mut Terminal, target: char, forward: bool, before: bool) {
    terminal.copy_command(StartJump { forward, before });
    assert!(terminal.copy_jump_target(target));
}

#[test]
fn find_and_till_repeat_skip_previous_targets_and_preserve_direction() {
    let mut terminal = terminal(20, "a-x-b-x-c-x-d");
    jump(&mut terminal, 'x', true, false);
    assert_eq!(position(&terminal), (2, 0));
    for (reverse, col) in [(false, 6), (true, 2), (false, 6)] {
        terminal.copy_command(RepeatJump { reverse });
        assert_eq!(position(&terminal), (col, 0));
    }
    jump(&mut terminal, 'x', false, false);
    assert_eq!(position(&terminal), (2, 0));

    terminal.copy_command(StartOfLine);
    jump(&mut terminal, 'x', true, true);
    assert_eq!(position(&terminal), (1, 0));
    for (reverse, col) in [(false, 5), (false, 9), (true, 7)] {
        terminal.copy_command(RepeatJump { reverse });
        assert_eq!(position(&terminal), (col, 0));
    }

    terminal.copy_command(EndOfContent);
    jump(&mut terminal, 'x', false, true);
    assert_eq!(position(&terminal), (11, 0));
    terminal.copy_command(RepeatJump { reverse: false });
    assert_eq!(position(&terminal), (7, 0));
}

#[test]
fn jumps_stay_on_the_displayed_row_and_match_whole_graphemes() {
    let mut wrapped = terminal(5, "abcdeX");
    jump(&mut wrapped, 'X', true, false);
    assert_eq!(position(&wrapped), (0, 0));
    let mut terminal = terminal(20, "a界b界e\u{301}e");
    jump(&mut terminal, '界', true, false);
    assert_eq!(position(&terminal), (1, 0));
    terminal.copy_command(RepeatJump { reverse: false });
    assert_eq!(position(&terminal), (4, 0));
    terminal.copy_command(StartOfLine);
    jump(&mut terminal, 'b', true, true);
    assert_eq!(position(&terminal), (1, 0));
    terminal.copy_command(EndOfContent);
    jump(&mut terminal, '界', false, true);
    assert_eq!(position(&terminal), (6, 0));
    terminal.copy_command(StartOfLine);
    jump(&mut terminal, 'e', true, false);
    assert_eq!(position(&terminal), (7, 0));
    jump(&mut terminal, 'e', false, false);
    assert_eq!(position(&terminal), (7, 0));
}

#[test]
fn other_end_preserves_selection_and_swaps_block_columns() {
    let mut terminal = terminal(12, "0123456789\r\nabcdefghij");
    for _ in 0..2 {
        terminal.copy_command(Motion(Right));
    }
    terminal.copy_command(CellSelection);
    for _ in 0..3 {
        terminal.copy_command(Motion(Right));
    }
    let selected = terminal.selected_text();
    terminal.copy_command(OtherEnd { horizontal: false });
    assert_eq!(position(&terminal), (2, 0));
    assert_eq!(terminal.selected_text(), selected);
    terminal.copy_command(Motion(Left));
    assert_eq!(terminal.selected_text().as_deref(), Some("12345"));
    terminal.copy_command(OtherEnd { horizontal: true });
    assert_eq!(position(&terminal), (5, 0));

    terminal.copy_command(Close);
    terminal.copy_command(Start);
    terminal.copy_command(HistoryTop);
    terminal.copy_command(StartOfLine);
    for _ in 0..2 {
        terminal.copy_command(Motion(Right));
    }
    terminal.copy_command(BlockSelection);
    terminal.copy_command(Motion(Down));
    for _ in 0..3 {
        terminal.copy_command(Motion(Right));
    }
    let selected = terminal.selected_text();
    terminal.copy_command(OtherEnd { horizontal: true });
    assert_eq!(position(&terminal), (2, 1));
    assert_eq!(terminal.selected_text(), selected);
    terminal.copy_command(OtherEnd { horizontal: false });
    assert_eq!(position(&terminal), (5, 0));
    assert_eq!(terminal.selected_text(), selected);
}

#[test]
fn cancel_and_close_clear_jump_state() {
    let mut terminal = terminal(12, "a-x-b-x");
    terminal.copy_command(StartJump {
        forward: true,
        before: false,
    });
    terminal.copy_command(CancelJump);
    assert!(!terminal.copy_jump_target('x'));
    jump(&mut terminal, 'x', true, false);
    terminal.copy_command(StartJump {
        forward: true,
        before: false,
    });
    terminal.copy_command(Close);
    terminal.copy_command(Start);
    assert!(!terminal.copy_jump_pending());
    let origin = position(&terminal);
    terminal.copy_command(RepeatJump { reverse: false });
    assert_eq!(position(&terminal), origin);
}

#[test]
fn selection_and_cursor_pins_follow_output_into_history() {
    let mut terminal = terminal(12, "0123456789\r\nabcdefghij\r\nprompt");
    for _ in 0..2 {
        terminal.copy_command(Motion(Right));
    }
    terminal.copy_command(CellSelection);
    for _ in 0..3 {
        terminal.copy_command(Motion(Right));
    }
    assert_eq!(terminal.selected_text().as_deref(), Some("2345"));
    terminal.write(b"\r\nnew output");
    assert_eq!(terminal.native.history_rows(), 1);
    terminal.copy_command(OtherEnd { horizontal: false });
    assert_eq!(position(&terminal), (2, 0));
    assert_eq!(terminal.scroll_offset(), 1);
    assert_eq!(terminal.selected_text().as_deref(), Some("2345"));
}

#[test]
fn line_selection_preserves_cursor_coordinates_inside_soft_wrap() {
    let mut terminal = terminal(5, "abcdeFGHIJ");
    terminal.copy_command(Motion(Right));
    terminal.copy_command(Motion(Right));
    terminal.copy_command(LineSelection);
    assert_eq!(terminal.selected_text().as_deref(), Some("abcdeFGHIJ\r\n"));
    terminal.copy_command(Motion(Down));
    assert_eq!(position(&terminal), (2, 1));
    terminal.copy_command(OtherEnd { horizontal: false });
    assert_eq!(position(&terminal), (2, 0));
    assert_eq!(terminal.selected_text().as_deref(), Some("abcdeFGHIJ\r\n"));
}

#[test]
fn keyboard_selection_keeps_wide_cells_and_restores_hidden_shell_cursor() {
    let mut terminal = terminal(12, "a界bc\r\n01234\r\nthird\r\nfourth\r\nprompt\x1b[?25l");
    terminal.copy_command(Motion(Right));
    terminal.copy_command(CellSelection);
    assert_eq!(terminal.selected_text().as_deref(), Some("界"));
    terminal.copy_command(Motion(Right));
    assert_eq!(terminal.selected_text().as_deref(), Some("界b"));
    terminal.copy_command(BlockSelection);
    terminal.copy_command(Motion(Down));
    assert_eq!(terminal.selected_text().as_deref(), Some("界b\r\n123"));
    terminal.copy_command(LineSelection);
    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("a界bc\r\n01234\r\n")
    );
    assert!(terminal.copy_cursor(None, false).0.is_some());
    let shell = terminal.native.cursor_position();
    terminal.copy_command(Close);
    assert!(terminal.selected_text().is_none());
    assert!(terminal.copy_cursor(None, false).0.is_none());
    assert_eq!(terminal.scroll_offset(), 0);
    assert_eq!(terminal.native.cursor_position(), shell);
}

#[test]
fn copy_mode_traverses_wide_wrap_without_stopping_on_padding() {
    let mut terminal = terminal(5, "abcd界👩🏽‍💻Z");
    terminal.copy_command(Motion(Right));
    terminal.copy_command(Motion(Right));
    terminal.copy_command(Motion(Right));
    assert_eq!(position(&terminal), (3, 0));
    terminal.copy_command(Motion(Right));
    assert_eq!(position(&terminal), (0, 1));
    terminal.copy_command(Motion(Right));
    assert_eq!(position(&terminal), (2, 1));
    terminal.copy_command(CellSelection);
    assert_eq!(terminal.selected_text().as_deref(), Some("👩🏽‍💻"));
    terminal.copy_command(Motion(Left));
    assert_eq!(position(&terminal), (0, 1));
    terminal.copy_command(Motion(Left));
    assert_eq!(position(&terminal), (3, 0));
}

#[test]
fn semantic_words_and_pages_move_in_retained_history() {
    let mut terminal = terminal(16, "  alpha,beta\r\nsecond\r\nthird\r\nfourth\r\nlast");
    for (motion, point) in [
        (FirstOccupied, (2, 0)),
        (SemanticRight, (7, 0)),
        (SemanticRight, (8, 0)),
        (SemanticRightEnd, (11, 0)),
        (SemanticLeft, (8, 0)),
    ] {
        terminal.copy_command(Motion(motion));
        assert_eq!(position(&terminal), point);
    }
    terminal.copy_command(Page(1));
    assert_eq!(position(&terminal), (8, 1));
    assert_eq!(terminal.scroll_offset(), 1);
    terminal.copy_command(Motion(Low));
    assert_eq!(position(&terminal), (0, 3));
    terminal.copy_command(HistoryBottom);
    assert_eq!(position(&terminal), (0, 4));
    assert_eq!(terminal.scroll_offset(), 0);
}

#[test]
fn long_motions_read_history_and_preserve_nested_brackets() {
    let text = format!("(\r\n({})\r\n)", "\r\n".repeat(60));
    let mut terminal = terminal(80, &text);
    terminal.copy_command(Motion(Bracket));
    assert_eq!(position(&terminal), (0, 62));
    assert_eq!(terminal.scroll_offset(), 0);
    terminal.copy_command(Motion(Bracket));
    assert_eq!(position(&terminal), (0, 0));
    assert_eq!(terminal.scroll_offset(), 60);
}

#[test]
fn alternate_copy_uses_the_active_screen_and_clears_pending_jump() {
    let mut terminal = terminal(10, "first\r\nsecond\r\nthird\r\nlast");
    terminal.copy_command(StartJump {
        forward: true,
        before: false,
    });
    terminal.write(b"\x1b[?1049h\x1b[HLEFT RIGHT");
    assert!(!terminal.copy_jump_pending());
    terminal.copy_command(StartOfLine);
    terminal.copy_command(Motion(SemanticRight));
    assert_eq!(position(&terminal), (5, 0));
    terminal.copy_command(CellSelection);
    assert_eq!(terminal.selected_text().as_deref(), Some("R"));
    terminal.write(b"\x1b[?1049l");
    terminal.copy_command(HistoryTop);
    assert_eq!(position(&terminal).1, 0);
    terminal.copy_command(StartOfLine);
    terminal.copy_command(CellSelection);
    assert_eq!(terminal.selected_text().as_deref(), Some("f"));
}

#[test]
fn resize_and_history_clear_use_current_grid() {
    let mut terminal = terminal(12, "discarded\r\nkept\r\nnext\r\nprompt");
    terminal.copy_command(EndOfContent);
    assert_eq!(position(&terminal), (8, 0));
    terminal.resize(Size::new(9, 3).unwrap()).unwrap();
    terminal.clear_scrollback();
    assert_eq!(terminal.native.history_rows(), 0);
    terminal.copy_command(HistoryTop);
    terminal.copy_command(EndOfContent);
    assert_eq!(position(&terminal), (3, 0));
}
