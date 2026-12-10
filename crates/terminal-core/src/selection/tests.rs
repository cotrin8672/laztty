use super::*;
use crate::{Scroll, Size};

fn screen(cols: u16, rows: u16, text: &str) -> Screen {
    let mut screen = Screen::new(Size::new(cols, rows).unwrap()).unwrap();
    screen.write_output(text.as_bytes());
    screen
}

#[test]
fn trailing_half_selects_the_whole_wide_cell() {
    let mut screen = screen(9, 4, "A界B");
    screen.begin_selection(2, 0, false, SelectionKind::Simple);
    screen.extend_selection(2, 0, true);
    assert_eq!(screen.frame().selection, std::slice::from_ref(&(1..=2)));
    assert_eq!(screen.selected_text().as_deref(), Some("界"));
}

#[test]
fn selection_clears_only_when_output_overwrites_it() {
    let mut screen = screen(8, 3, "ABCDE");
    screen.begin_selection(0, 0, false, SelectionKind::Simple);
    screen.extend_selection(4, 0, true);
    screen.write_output(b"\x1b[2;1HX");
    assert_eq!(screen.selected_text().as_deref(), Some("ABCDE"));
    screen.write_output(b"\x1b[1;2HX");
    assert_eq!(screen.selected_text(), None);
    assert!(screen.frame().selection.is_empty());
}

#[test]
fn selected_output_tracks_history_and_replacement_drops_it() {
    let mut screen = screen(10, 3, "first\r\nsecond\r\nthird");
    screen.begin_selection(2, 1, false, SelectionKind::Word);
    screen.write_output(b"\r\nfourth\r\nfifth");
    assert_eq!(screen.selected_text().as_deref(), Some("second"));
    assert!(screen.frame().selection.is_empty());
    screen.ghostty.scroll(Scroll::Top);
    assert_eq!(screen.frame().selection, std::slice::from_ref(&(10..=15)));

    screen.ghostty.scroll(Scroll::Bottom);
    screen.begin_selection(0, 1, false, SelectionKind::Word);
    screen.write_output(b"\x1b[2;9HX");
    assert_eq!(screen.selected_text().as_deref(), Some("fourth"));
    screen.write_output(b"\x1b[2;2HX");
    assert_eq!(screen.selected_text(), None);
}

#[test]
fn selection_distinguishes_hard_and_soft_breaks() {
    let mut screen = screen(5, 4, "abc👩🏽‍💻xy\r\nend");
    screen.begin_selection(0, 0, false, SelectionKind::Simple);
    assert!(screen.selected_text().is_none());
    screen.extend_selection(1, 1, true);
    assert_eq!(screen.selected_text().as_deref(), Some("abc👩🏽‍💻xy"));
    screen.extend_selection(2, 2, true);
    assert_eq!(screen.selected_text().as_deref(), Some("abc👩🏽‍💻xy\r\nend"));
    screen.begin_selection(4, 0, false, SelectionKind::Simple);
    screen.extend_selection(4, 0, true);
    assert_eq!(screen.frame().selection, std::slice::from_ref(&(3..=4)));
    assert_eq!(screen.selected_text().as_deref(), Some("👩🏽‍💻"));
    screen.begin_selection(2, 2, true, SelectionKind::Simple);
    screen.extend_selection(0, 0, false);
    assert_eq!(screen.selected_text().as_deref(), Some("abc👩🏽‍💻xy\r\nend"));
}

#[test]
fn rectangle_expands_wide_cells_per_row_and_tracks_writes() {
    let mut screen = screen(8, 4, "a界bcdef\r\n012界567\r\nAxe\u{301}DEF!!");
    screen.begin_selection(3, 2, true, SelectionKind::Block);
    screen.extend_selection(2, 0, false);
    assert_eq!(screen.frame().selection, [1..=3, 10..=12, 18..=19]);
    assert_eq!(
        screen.selected_text().as_deref(),
        Some("界b\r\n2界\r\ne\u{301}D")
    );
    screen.write_output(b"\x1b[2;7HZ");
    assert!(screen.selected_text().is_some());
    screen.write_output(b"\x1b[2;4HZ");
    assert!(screen.selected_text().is_none());
}

#[test]
fn word_and_line_selection_cross_soft_wraps() {
    let mut wrapped = screen(6, 4, "aa hello.txt zz");
    wrapped.begin_selection(0, 1, true, SelectionKind::Word);
    assert_eq!(wrapped.selected_text().as_deref(), Some("hello.txt"));
    wrapped.begin_selection(0, 1, true, SelectionKind::Line);
    assert_eq!(
        wrapped.selected_text().as_deref(),
        Some("aa hello.txt zz\r\n")
    );
    let mut wide = screen(5, 3, "abcd𠮷!");
    wide.begin_selection(4, 0, false, SelectionKind::Simple);
    wide.extend_selection(4, 0, true);
    assert_eq!(wide.selected_text().as_deref(), Some("𠮷"));
}

#[test]
fn preceding_row_can_anchor_selection_only_while_drawn() {
    let mut screen = screen(8, 3, "old\r\nnew\r\nthird\r\nlast");
    assert!(!screen.begin_selection(0, -1, false, SelectionKind::Simple));
    screen.scroll_fraction = 0.5;
    assert!(screen.begin_selection(0, -1, false, SelectionKind::Simple));
    assert!(screen.extend_selection(2, 0, true));
    assert_eq!(screen.selected_text().as_deref(), Some("old\r\nnew"));
    let frame = screen.frame_with_overscan(true);
    assert!(frame.preceding.unwrap().selection[0].contains(&0));
    assert!(frame.selection[0].contains(&2));
    assert!(!screen.extend_selection(0, -2, false));
    assert_eq!(screen.selected_text().as_deref(), Some("old\r\nnew"));
    screen.ghostty.scroll(Scroll::Top);
    assert!(!screen.begin_selection(0, -1, false, SelectionKind::Simple));
}

#[test]
fn command_output_uses_the_displayed_row_after_the_viewport_scrolls() {
    let output = ["one", "two", "three", "four"]
        .map(|name| {
            format!("\x1b]133;A\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07{name}\r\n\x1b]133;D;0\x07")
        })
        .concat();
    let mut screen = screen(20, 2, &output);
    screen.ghostty.scroll(Scroll::Delta(1));
    screen.scroll_fraction = 0.5;
    let shown_offset = screen.ghostty.scroll_offset() as u32;
    let shown_revision = screen.revision;
    let shown_row = screen.pointer_row(-1).unwrap();
    assert_eq!(
        screen.ghostty.command_output(0, shown_row).as_deref(),
        Some("three")
    );

    screen.ghostty.scroll(Scroll::Delta(1));
    screen.scroll_fraction = 0.0;
    assert_ne!(screen.ghostty.scroll_offset(), shown_offset as usize);
    assert!(screen.pointer_row(-1).is_none());
    assert_eq!(
        screen
            .command_output_from_frame(0, -1, shown_offset, shown_revision)
            .as_deref(),
        Some("three")
    );

    screen.write_output(b"new output");
    assert!(
        screen
            .command_output_from_frame(0, -1, shown_offset, shown_revision)
            .is_none()
    );
}

#[test]
fn pending_synchronized_output_does_not_change_mouse_selection() {
    let mut screen = screen(8, 3, "old");
    screen.write_output(b"\x1b[?2026h\rnew");
    assert!(!screen.begin_selection(0, 0, false, SelectionKind::Word));
    assert!(screen.selected_text().is_none());
    screen.write_output(b"\x1b[?2026l");
    assert!(screen.begin_selection(0, 0, false, SelectionKind::Word));
    assert_eq!(screen.selected_text().as_deref(), Some("new"));
}

#[test]
fn clear_scrollback_drops_only_selections_touching_erased_history() {
    let content = "old\r\none\r\ntwo\r\nlast";
    let mut historical = screen(10, 3, content);
    historical.ghostty.scroll(Scroll::Top);
    historical.begin_selection(0, 0, false, SelectionKind::Word);
    assert_eq!(historical.selected_text().as_deref(), Some("old"));
    historical.ghostty.clear_scrollback();
    assert!(historical.selected_text().is_none());
    assert!(historical.frame().selection.is_empty());

    let mut active = screen(10, 3, content);
    active.begin_selection(0, 0, false, SelectionKind::Word);
    active.ghostty.clear_scrollback();
    assert_eq!(active.selected_text().as_deref(), Some("one"));
    assert_eq!(active.frame().selection, std::slice::from_ref(&(0..=2)));
}

#[test]
fn pty_scrollback_erase_clears_selection_before_history_can_refill() {
    for erase in [b"\x1b[3J".as_slice(), b"\x1b[?3J".as_slice()] {
        for split in 0..=erase.len() {
            let mut screen = screen(10, 3, "old\r\none\r\ntwo\r\nlast");
            screen.ghostty.scroll(Scroll::Top);
            screen.begin_selection(0, 0, false, SelectionKind::Word);
            assert_eq!(screen.selected_text().as_deref(), Some("old"));
            let mut parser = crate::control_strings::ControlStrings::default();
            parser.advance(&mut screen, &erase[..split]);
            let mut tail = erase[split..].to_vec();
            tail.extend_from_slice(b"\r\nrefilled");
            parser.advance(&mut screen, &tail);
            assert_eq!(screen.ghostty.native().history_rows(), 1);
            assert!(
                screen.selected_text().is_none(),
                "{erase:?} split at {split}"
            );
            assert!(screen.frame().selection.is_empty());
        }
    }
}
