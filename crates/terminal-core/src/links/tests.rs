use super::*;
use crate::{Scroll, Size};

fn screen(cols: u16, rows: u16, text: &str) -> Screen {
    let mut screen = Screen::new(Size::new(cols, rows).unwrap()).unwrap();
    screen.write_output(text.as_bytes());
    screen
}

#[test]
fn attached_link_hit_uses_the_presented_viewport_and_preceding_row() {
    let screen = screen(32, 2, "https://example.org/old\r\nsecond\r\nthird");
    assert!(screen.link_in_viewport(1, 0, false, 0).is_none());
    assert!(screen.link_in_viewport(1, -1, false, 0).is_none());
    assert!(screen.link_in_viewport(1, 0, false, 2).is_none());
    let old = screen.link_in_viewport(1, 0, false, 1).unwrap();
    let preceding = screen.link_in_viewport(1, -1, true, 0).unwrap();
    assert_eq!(old.target, "https://example.org/old");
    assert_eq!(old.target, preceding.target);
    assert_eq!(old.cells, preceding.cells);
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

#[test]
fn find_link_fetches_each_cell_at_most_once() {
    use std::{cell::RefCell, collections::HashMap};

    let text = "see https://example.org/path end";
    let cells: Vec<LinkCell> = text
        .chars()
        .map(|ch| LinkCell {
            text: ch.to_string(),
            target: None,
            hidden: false,
            tail: false,
            spacer: false,
        })
        .collect();
    let counts = RefCell::new(HashMap::<i64, usize>::new());
    let link = find_link(
        10,
        40,
        0..40,
        cells.len() as i64,
        |i| {
            *counts.borrow_mut().entry(i).or_default() += 1;
            usize::try_from(i)
                .ok()
                .and_then(|i| cells.get(i))
                .map(|c| LinkCell {
                    text: c.text.clone(),
                    target: c.target.clone(),
                    hidden: c.hidden,
                    tail: c.tail,
                    spacer: c.spacer,
                })
        },
        |_| false,
    )
    .unwrap();
    assert_eq!(link.target, "https://example.org/path");
    assert_eq!(link.cells, 4..=27);
    assert!(
        counts.borrow().values().all(|&count| count == 1),
        "each queried cell should be fetched once: {:?}",
        counts.borrow()
    );
}

#[test]
fn find_link_caches_wide_cells_and_explicit_osc8_targets() {
    use std::{cell::RefCell, collections::HashMap};

    let cells = [
        LinkCell {
            text: "界".into(),
            target: Some("https://example.org/osc8".into()),
            hidden: false,
            tail: false,
            spacer: false,
        },
        LinkCell {
            text: String::new(),
            target: None,
            hidden: false,
            tail: true,
            spacer: true,
        },
        LinkCell {
            text: "!".into(),
            target: None,
            hidden: false,
            tail: false,
            spacer: false,
        },
    ];
    let counts = RefCell::new(HashMap::<i64, usize>::new());
    let link = find_link(
        1,
        10,
        0..10,
        cells.len() as i64,
        |i| {
            *counts.borrow_mut().entry(i).or_default() += 1;
            usize::try_from(i)
                .ok()
                .and_then(|i| cells.get(i))
                .map(|c| LinkCell {
                    text: c.text.clone(),
                    target: c.target.clone(),
                    hidden: c.hidden,
                    tail: c.tail,
                    spacer: c.spacer,
                })
        },
        |_| false,
    )
    .unwrap();
    assert_eq!(link.target, "https://example.org/osc8");
    assert_eq!(link.cells, 0..=1);
    assert!(
        counts.borrow().values().all(|&count| count == 1),
        "each queried cell should be fetched once: {:?}",
        counts.borrow()
    );
}

#[test]
fn find_link_caches_soft_wrapped_urls_and_out_of_bounds_none_cells() {
    use std::{cell::RefCell, collections::HashMap};

    let text = "https://example.org/wrapped";
    let cells: Vec<LinkCell> = text
        .chars()
        .map(|ch| LinkCell {
            text: ch.to_string(),
            target: None,
            hidden: false,
            tail: false,
            spacer: false,
        })
        .collect();
    let counts = RefCell::new(HashMap::<i64, usize>::new());
    let link = find_link(
        22,
        16,
        0..32,
        cells.len() as i64,
        |i| {
            *counts.borrow_mut().entry(i).or_default() += 1;
            usize::try_from(i)
                .ok()
                .and_then(|i| cells.get(i))
                .map(|c| LinkCell {
                    text: c.text.clone(),
                    target: c.target.clone(),
                    hidden: c.hidden,
                    tail: c.tail,
                    spacer: c.spacer,
                })
        },
        |row| row == 0,
    )
    .unwrap();
    assert_eq!(link.target, text);
    assert_eq!(link.cells, 0..=cells.len() - 1);
    assert!(counts.borrow().values().all(|&count| count == 1));
}

#[test]
fn web_address_accepts_only_clean_http_and_https_urls() {
    for valid in [
        "https://example.org",
        "http://example.org/path?a=1#frag",
        "HTTPS://EXAMPLE.ORG:8443/別",
        "http://[::1]:8080/path",
        "https://[2001:db8::1]/test",
        "https://[2001:db8::1]:65535/",
    ] {
        assert!(web_address(valid), "{valid}");
    }
    for invalid in [
        "file:///C:/app.exe",
        "javascript:alert(1)",
        "https://",
        "http:///no-host",
        "https://example.org/a b",
        "https://example.org/a\\b",
        "https://example.org/a\nb",
        "https://example.org/<tag>",
        "https://example.org/\"quoted\"",
        "http://example.org:65536/path",
        "https://example.org:99999/path",
        "http://[::1]:70000/path",
    ] {
        assert!(!web_address(invalid), "{invalid}");
    }
}

#[test]
fn local_file_uri_works_as_an_explicit_label_or_a_printed_url() {
    let uri = "file:///C:/reports/figure%201.png";
    let screen = screen(
        80,
        3,
        &format!(
            "\x1b]8;;{uri}\x07図\x1b]8;;\x07!\r\n({uri}).\r\n\x1b]8;;file://other/C:/figure.png\x07remote"
        ),
    );
    let explicit = screen.link(1, 0, false).unwrap();
    assert_eq!(explicit.target, uri);
    assert_eq!(explicit.cells, 0..=1);
    assert!(screen.link(2, 0, false).is_none());
    let plain = screen.link(5, 1, false).unwrap();
    assert_eq!(plain.target, uri);
    assert!(screen.link(0, 2, false).is_none());
}
