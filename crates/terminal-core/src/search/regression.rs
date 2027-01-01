use super::{HistorySearch, MatchType, TerminalSession};

use crate::{Screen, SelectionKind, Size};
use portable_pty::native_pty_system;
use proptest::{prelude::*, test_runner::TestCaseResult};
use std::ops::RangeInclusive;
use std::sync::mpsc;

fn terminal(cols: u16, rows: u16) -> TerminalSession {
    TerminalSession::test_session(
        move || Screen::new(Size::new(cols, rows).unwrap()).unwrap(),
        |_| {},
        crossbeam_channel::never(),
        mpsc::channel().0,
    )
}

fn write(terminal: &TerminalSession, text: &str) {
    terminal.test_write(text.as_bytes());
}

fn assert_matches(
    terminal: &TerminalSession,
    search: &mut HistorySearch,
    current: Option<&str>,
    expected: &[(RangeInclusive<usize>, bool)],
) {
    let frame = terminal.search_snapshot(search);
    let visible: Vec<_> = search.visible_matches(&frame).collect();
    assert_eq!(visible, expected, "query {:?}", search.query());
    assert_eq!(search.count(), expected.len(), "query {:?}", search.query());
    assert_eq!(
        terminal.search_match_text(search).as_deref(),
        current,
        "query {:?}",
        search.query(),
    );
}

#[test]
fn snapshot_search_preserves_ascii_padding_and_wrapped_lines() {
    let mut screen = Screen::new(Size::new(12, 2).unwrap()).unwrap();
    screen.write_output(
        concat!(
            "  alpha  \r\n",
            "A\x1b[5GB\r\n",
            "123456789012alpha\r\n",
            "e\u{301} é\r\n",
            "tail",
        )
        .as_bytes(),
    );
    let history = screen.ghostty.search_capture().unwrap();
    assert!(matches!(history, super::SearchCapture::Snapshot(_)));

    for (pattern, text) in [
        ("^ {2}alpha {2}$", Some("  alpha  ")),
        ("^A {3}B$", Some("A   B")),
        ("12alpha$", Some("12alpha")),
        ("\u{301}", Some("e\u{301}")),
        ("é$", Some("é")),
        ("^|$", None),
    ] {
        let mut hits = Vec::new();
        super::find_matches(&history, &super::Regex::new(pattern).unwrap(), &mut hits);
        assert_eq!(hits.len(), usize::from(text.is_some()), "{pattern}");
        let copied = hits.first().map(|hit| history.text_for_hit(*hit));
        assert_eq!(copied.as_deref(), text, "{pattern}");
    }
}

#[test]
fn selection_and_regex_matches_keep_grapheme_cell_ranges() {
    let terminal = terminal(8, 8);
    write(
        &terminal,
        &format!("{}\x1b[2J\x1b[H", "filler\r\n".repeat(24)),
    );
    write(
        &terminal,
        concat!(
            "abcdefgh界e\u{301}👩\u{200d}💻!\r\n",
            "A\x1b[5GB\r\n\x1b]8;id=search;https://example.invalid/url-only-text\x1b\\",
            "C   D  \x1b]8;;\x1b\\\r\n",
            "v\x1b[8msecret\x1b[28mz\r\n",
            "seed 界",
        ),
    );
    terminal.selection_start(5, 5, false, SelectionKind::Simple);
    terminal.selection_extend(6, 5, true);
    let mut search = terminal.begin_search();
    assert_eq!(search.query(), "界");
    assert_matches(
        &terminal,
        &mut search,
        Some("界"),
        &[(8..=9, false), (45..=46, true)],
    );
    terminal.clear_selection();

    for (query, current, expected) in [
        ("h界e", "h界e\u{301}", 31..=34),
        ("\\x{301}", "e\u{301}", 34..=34),
        ("\\x{200d}", "👩\u{200d}💻", 35..=36),
        ("^A {3}B$", "A   B", 32..=36),
        ("^C {3}D {2}$", "C   D  ", 32..=38),
        ("^v {6}z$", "v      z", 32..=39),
    ] {
        search.set_query(query.to_owned(), MatchType::Regex);
        assert_matches(&terminal, &mut search, Some(current), &[(expected, true)]);
    }
    search.set_query("👩|💻".to_owned(), MatchType::Regex);
    assert_matches(
        &terminal,
        &mut search,
        Some("👩\u{200d}💻"),
        &[(35..=36, false), (35..=36, true)],
    );
    terminal.search_step(&mut search, false, false);
    assert_matches(
        &terminal,
        &mut search,
        Some("👩\u{200d}💻"),
        &[(35..=36, true), (35..=36, false)],
    );
    for query in ["secret", "url-only-text", "!A", "^"] {
        search.set_query(query.to_owned(), MatchType::Regex);
        assert_matches(&terminal, &mut search, None, &[]);
    }
}

#[test]
fn clearing_the_query_releases_the_captured_scrollback() {
    let terminal = terminal(8, 3);
    write(&terminal, "old\r\na\r\nb\r\nc");
    let mut search = terminal.begin_search();
    search.set_query("old".into(), MatchType::CaseSensitive);
    assert_eq!(
        terminal.search_match_text(&mut search).as_deref(),
        Some("old")
    );

    // The search UI can stay open with no query. It should no longer hold
    // a potentially large scrollback capture after the next refresh.
    search.set_query(String::new(), MatchType::CaseSensitive);
    assert_eq!(terminal.search_match_text(&mut search), None);
    assert_eq!(search.count(), 0);
    assert!(search.history.is_none());
}

#[test]
fn smart_case_steps_and_pages_wrap_between_distinct_matches() {
    let terminal = terminal(8, 3);
    write(&terminal, "tag\r\nTag\r\ntAg\r\nTAG");
    let mut search = terminal.begin_search();
    search.set_query("tag".into(), MatchType::SmartCase);
    assert_eq!(
        terminal.search_match_text(&mut search).as_deref(),
        Some("TAG")
    );
    assert_eq!((search.number(), search.count()), (1, 4));

    // The search bar leaves two rows per page. Match numbers start at the newest.
    for (newer, page, text, number) in [
        (true, false, "tag", 4),
        (false, true, "TAG", 1),
        (false, true, "Tag", 3),
        (true, true, "TAG", 1),
        (false, false, "tAg", 2),
        (true, false, "TAG", 1),
    ] {
        terminal.search_step(&mut search, newer, page);
        assert_eq!(
            terminal.search_match_text(&mut search).as_deref(),
            Some(text)
        );
        assert_eq!(search.number(), number);
    }

    search.set_query("Tag".into(), MatchType::SmartCase);
    assert_eq!(
        terminal.search_match_text(&mut search).as_deref(),
        Some("Tag")
    );
    assert_eq!(search.count(), 1);
}

#[test]
fn repeated_search_refreshes_after_pty_output_resize_and_alternate_screen() {
    let terminal = terminal(5, 6);
    write(&terminal, "abcd界Q\r\nnext CACHE\r\n");
    let mut search = terminal.begin_search();
    search.set_query("CACHE".to_owned(), MatchType::CaseSensitive);
    assert_matches(&terminal, &mut search, Some("CACHE"), &[(15..=19, true)]);
    write(&terminal, "CACHE");
    assert_matches(
        &terminal,
        &mut search,
        Some("CACHE"),
        &[(15..=19, true), (20..=24, false)],
    );
    let mut fresh = terminal.begin_search();
    fresh.set_query("CACHE".to_owned(), MatchType::CaseSensitive);
    assert_matches(
        &terminal,
        &mut fresh,
        Some("CACHE"),
        &[(15..=19, false), (20..=24, true)],
    );

    let mut wrap = terminal.begin_search();
    wrap.set_query("d界Q".to_owned(), MatchType::CaseSensitive);
    assert_matches(&terminal, &mut wrap, Some("d界Q"), &[(3..=7, true)]);
    let pair = native_pty_system()
        .openpty(Size::new(5, 6).unwrap().pty())
        .unwrap();
    *terminal.master.lock().unwrap() = Some(pair.master);
    terminal.resize(10, 6).unwrap();
    assert_matches(&terminal, &mut wrap, Some("d界Q"), &[(3..=6, true)]);
    let mut fresh = terminal.begin_search();
    fresh.set_query("d界Q".to_owned(), MatchType::CaseSensitive);
    assert_matches(&terminal, &mut fresh, Some("d界Q"), &[(3..=6, true)]);
    assert_matches(
        &terminal,
        &mut search,
        Some("CACHE"),
        &[(15..=19, true), (20..=24, false)],
    );

    write(&terminal, "\x1b[?1049h\x1b[Halt CACHE");
    assert_matches(&terminal, &mut wrap, None, &[]);
    assert_matches(&terminal, &mut search, Some("CACHE"), &[(4..=8, true)]);
    write(&terminal, "\x1b[?1049l");
    assert_matches(&terminal, &mut wrap, Some("d界Q"), &[(3..=6, true)]);
    assert_matches(
        &terminal,
        &mut search,
        Some("CACHE"),
        &[(15..=19, true), (20..=24, false)],
    );
}

#[test]
fn scrollback_erasure_invalidates_repeated_search_and_highlight() {
    let terminal = terminal(8, 4);
    write(&terminal, "early\r\none\r\ntwo\r\nthree\r\nfour");
    let mut search = terminal.begin_search();
    search.set_query("early".to_owned(), MatchType::CaseSensitive);
    assert_matches(&terminal, &mut search, Some("early"), &[(0..=4, true)]);
    assert_eq!(terminal.snapshot().scroll_offset, 1);
    write(&terminal, "\x1b[3J");
    assert_matches(&terminal, &mut search, None, &[]);
    assert_eq!(terminal.snapshot().scroll_offset, 0);
}

#[test]
fn scrollback_page_eviction_drops_cached_matches_and_keeps_recent_rows() {
    let terminal = terminal(16, 4);
    write(&terminal, "oldest flag\r\none\r\ntwo\r\nthree\r\nfour");
    let mut search = terminal.begin_search();
    search.set_query("oldest flag".to_owned(), MatchType::CaseSensitive);
    assert_matches(
        &terminal,
        &mut search,
        Some("oldest flag"),
        &[(0..=10, true)],
    );

    write(
        &terminal,
        &format!("\r\n{}newest flag", "tick\r\n".repeat(13_000)),
    );
    assert_matches(&terminal, &mut search, None, &[]);
    assert!(terminal.snapshot().scroll_offset > 0);

    terminal.scroll_to_bottom();
    search.set_query("newest flag".to_owned(), MatchType::CaseSensitive);
    assert_matches(
        &terminal,
        &mut search,
        Some("newest flag"),
        &[(48..=58, true)],
    );
}

fn compare_with_fresh_search(
    terminal: &TerminalSession,
    cached: &mut HistorySearch,
) -> TestCaseResult {
    let frame = terminal.search_snapshot(cached);
    let mut fresh = terminal.begin_search();
    fresh.set_query(cached.query().to_owned(), cached.kind());
    terminal.search_match_text(&mut fresh);
    prop_assert_eq!(
        &cached.matches,
        &fresh.matches,
        "query {:?}",
        cached.query()
    );

    // A new search starts at the newest match. Align the selected match while
    // retaining the cached search across writes and query changes.
    for _ in 1..cached.number() {
        terminal.search_step(&mut fresh, false, false);
    }
    prop_assert_eq!(
        terminal.search_match_text(cached),
        terminal.search_match_text(&mut fresh),
        "query {:?}",
        cached.query(),
    );
    prop_assert_eq!(
        cached.visible_matches(&frame).collect::<Vec<_>>(),
        fresh.visible_matches(&frame).collect::<Vec<_>>(),
        "query {:?}",
        cached.query(),
    );
    Ok(())
}

proptest! {
    #[test]
    fn cached_and_fresh_searches_agree_across_history_revisions(
        lines in proptest::collection::vec(
            proptest::sample::select(vec![
                "wrapTAG界e\u{301}Z\r\n",
                "tag \x1b[8mtag\x1b[28m\r\n",
                "no hit\r\n",
                "界 tag\r\n",
            ]),
            2..8,
        ),
    ) {
        let terminal = terminal(8, 5);
        write(&terminal, &"old tag\r\n".repeat(6));
        let mut cached = terminal.begin_search();
        cached.set_query("tag".to_owned(), MatchType::IgnoreCase);
        compare_with_fresh_search(&terminal, &mut cached)?;
        prop_assert_eq!(cached.count(), 6);

        for line in lines {
            write(&terminal, line);
            compare_with_fresh_search(&terminal, &mut cached)?;
        }
        cached.set_query("界|e\u{301}|tag".to_owned(), MatchType::Regex);
        compare_with_fresh_search(&terminal, &mut cached)?;

        for output in [
            "\x1b[?1049h\x1b[Halt tag",
            "\x1b[?1049l",
            "\x1b[3J",
        ] {
            write(&terminal, output);
            compare_with_fresh_search(&terminal, &mut cached)?;
        }
    }
}

#[test]
fn sized_text_can_be_copied_from_a_lower_cell_and_is_found_once() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let terminal = terminal(12, 5);
    write(&terminal, "X\x1b]66;s=2:w=2;AB\x07Y");
    terminal.selection_start(2, 1, false, SelectionKind::Simple);
    terminal.selection_extend(2, 1, true);
    let mut search = terminal.begin_search();
    assert_eq!(search.query(), "AB");
    assert_matches(&terminal, &mut search, Some("AB"), &[(1..=4, true)]);

    search.set_query("XABY".into(), MatchType::CaseSensitive);
    assert_matches(&terminal, &mut search, Some("XABY"), &[(0..=5, true)]);
}

#[test]
fn session_recent_text_preserves_viewport_fractional_scroll_and_attachment_views() {
    let session = terminal(12, 3);
    for i in 0..10 {
        write(&session, &format!("hist{i}\r\n"));
    }
    write(
        &session,
        "xxxxxxxxxxx界e\u{301}\r\n\x1b[8m界H\x1b[28mQ\x1b[41m  \x1b[0m",
    );
    let expected = "xxxxxxxxxxx\n界e\u{301}\n   Q\n";
    assert_eq!(session.recent_text(None).unwrap(), expected);
    assert_eq!(session.recent_text(Some(2)).unwrap(), "界e\u{301}\n   Q\n");
    assert_eq!(
        session.recent_text(Some(4)).unwrap(),
        format!("hist9\n{expected}")
    );
    assert!(session.recent_text(Some(0)).is_err());
    assert!(session.recent_text(Some(10_001)).is_err());

    assert!(session.scroll_precise_for_frame(0.5));
    let before = session.frame_with_overscan(true);
    assert_eq!((before.scroll_offset, before.scroll_fraction), (0, 0.5));
    assert!(before.preceding.is_some());
    assert_eq!(session.recent_text(None).unwrap(), expected);
    assert_eq!(session.recent_text(Some(1)).unwrap(), "   Q\n");
    let after = session.frame_with_overscan(true);
    assert_eq!((after.scroll_offset, after.scroll_fraction), (0, 0.5));
    assert_eq!(after.cells, before.cells);
    assert_eq!(
        after.preceding.as_ref().map(|row| &row.cells),
        before.preceding.as_ref().map(|row| &row.cells),
    );

    session.scroll(4);
    let before = session.snapshot();
    assert_eq!(before.scroll_offset, 4);
    assert_eq!(session.recent_text(None).unwrap(), expected);
    assert_eq!(session.recent_text(Some(2)).unwrap(), "界e\u{301}\n   Q\n");
    let after = session.snapshot();
    assert_eq!(after.scroll_offset, 4);
    assert_eq!(after.cells, before.cells);

    session.scroll_to_bottom();
    assert!(session.scroll_attachment_by_lines(1, 4));
    let before = session.frame_for_attachment(1, false).0;
    assert_eq!(before.scroll_offset, 4);
    assert_eq!(session.recent_text(None).unwrap(), expected);
    let after = session.frame_for_attachment(1, false).0;
    assert_eq!(after.scroll_offset, 4);
    assert_eq!(after.cells, before.cells);

    write(&session, "\x1b[?1049h\x1b[Halt0\r\nalt1\r\nalt2");
    assert_eq!(session.recent_text(None).unwrap(), "alt0\nalt1\nalt2\n");
    assert_eq!(session.recent_text(Some(1)).unwrap(), "alt2\n");
    write(&session, "\x1b[?1049l");
    assert_eq!(session.recent_text(None).unwrap(), expected);
}
