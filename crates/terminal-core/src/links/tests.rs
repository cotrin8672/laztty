use super::*;
use crate::{Scroll, Size};

fn screen(cols: u16, rows: u16, text: &str) -> Screen {
    let mut screen = Screen::new(Size::new(cols, rows).unwrap()).unwrap();
    screen.write_output(text.as_bytes());
    screen
}

#[test]
fn native_link_hit_testing_uses_explicit_links_and_wrapped_visible_text() {
    let screen = screen(
        12,
        4,
        "\x1b]8;;https://example.org/a\x1b\\界\x1b]8;;\x1b\\\r\nhttps://example.org/abc",
    );
    let explicit = screen.link(1, 0, false).unwrap();
    assert_eq!(explicit.target, "https://example.org/a");
    assert_eq!(explicit.cells, 0..=1);
    let wrapped = screen.link(3, 2, false).unwrap();
    assert_eq!(wrapped.target, "https://example.org/abc");
}

#[test]
fn urls_follow_soft_wraps_and_the_viewport_but_exclude_punctuation() {
    let mut screen = screen(12, 4, "界 (https://example.org/a_(b)).\r\nnext\r\nlast");
    screen.ghostty.scroll(Scroll::Top);
    let link = screen.link(3, 1, false).unwrap();
    assert_eq!(link.target, "https://example.org/a_(b)");
    assert_eq!(link.cells, 4..=28);
    assert!(screen.link(5, 2, false).is_none());
    assert!(screen.link(0, 0, false).is_none());
    screen.ghostty.scroll(Scroll::Bottom);
    assert_eq!(screen.link(3, 0, false).unwrap().target, link.target);
}

#[test]
fn explicit_labels_handle_wide_cells_and_end_at_osc_close() {
    let screen = screen(
        24,
        3,
        "\x1b]8;;https://example.org/別\x1b\\文 書\x1b]8;;\x1b\\!\r\n\x1b]8;;file:///C:/app.exe\x07local",
    );
    for col in 0..5 {
        let link = screen.link(col, 0, false).unwrap();
        assert_eq!(link.target, "https://example.org/別");
        assert_eq!(link.cells, 0..=4);
    }
    assert!(screen.link(5, 0, false).is_none());
    assert!(screen.link(0, 1, false).is_none());
}

#[test]
fn fractional_link_hit_and_underline_span_both_drawn_rows() {
    let mut screen = screen(12, 3, "https://example.org/abc\r\nnext\r\nlast");
    assert!(screen.link(0, -1, true).is_none());
    screen.scroll_fraction = 0.5;
    assert!(screen.link(0, -2, true).is_none());
    assert!(screen.link(0, -1, false).is_none());
    let mut frame = screen.frame_with_overscan(true);
    let url = "https://example.org/abc";
    assert_eq!(screen.link(0, -1, true).unwrap().target, url);
    assert!(screen.decorate_link(&mut frame, 0, -1));
    let preceding = frame.preceding.unwrap();
    assert!(preceding.cells.iter().all(|cell| cell.underline.is_some()));
    assert!(
        frame.cells[..url.len() - 12]
            .iter()
            .all(|cell| cell.underline.is_some())
    );
    assert!(frame.cells[url.len() - 12].underline.is_none());
    screen.ghostty.scroll(Scroll::Top);
    assert!(screen.link(0, -1, true).is_none());
}

#[test]
fn pending_synchronized_output_does_not_expose_hit_targets() {
    let mut screen = screen(24, 3, "unchanged");
    screen.write_output(b"\x1b[?2026h\rhttps://example.org");
    assert!(screen.link(0, 0, true).is_none());
    screen.write_output(b"\x1b[?2026l");
    assert_eq!(
        screen.link(0, 0, true).unwrap().target,
        "https://example.org"
    );
}
