use super::*;
use crate::{
    CopyCommand as Copy, CopyMotion, MatchType, SelectionGesture as Gesture, SelectionHit,
};

#[test]
fn selections_use_the_presented_rows_and_are_private_to_the_attachment() {
    let (terminal, _input) = terminal(12, 3);
    output(&terminal, b"one two\r\nabc def\r\nthird\r\nfourth\r\nfifth");
    assert!(terminal.scroll_attachment_for_frame(HISTORY, 1.5, false));
    let (_, history) = terminal.frame_for_attachment(HISTORY, true);
    let hit = SelectionHit {
        col: 0,
        row: -1,
        right: false,
        gesture: Gesture::Word,
        scroll_offset: 1,
        screen_revision: history.screen_revision.unwrap(),
    };
    let select = |gesture, row, col, right| {
        terminal.select_attachment(
            HISTORY,
            SelectionHit {
                gesture,
                row,
                col,
                right,
                ..hit
            },
        )
    };
    let selected = || terminal.attachment_selection(HISTORY).unwrap_or_default();
    terminal.select_attachment(HISTORY, hit);
    assert_eq!(selected(), "one");
    assert!(
        !terminal
            .frame_for_attachment(HISTORY, true)
            .0
            .preceding
            .unwrap()
            .selection
            .is_empty()
    );
    assert!(
        terminal
            .frame_for_attachment(LIVE, true)
            .0
            .selection
            .is_empty()
    );
    assert!(terminal.attachment_selection(LIVE).is_none());
    select(Gesture::Start, 0, 0, false);
    select(Gesture::Extend, 0, 2, true);
    assert_eq!(selected(), "abc");
    select(Gesture::Shift { block: false }, 0, 5, true);
    assert_eq!(selected(), "abc de");
    select(Gesture::Block, -1, 0, false);
    select(Gesture::Extend, 0, 1, true);
    assert_eq!(selected(), "on\r\nab");
    select(Gesture::Line, 0, 2, false);
    assert_eq!(selected(), "abc def\r\n");
    output(&terminal, b"\r\nsixth");
    // A revision which this attachment never saw cannot replace its selection.
    terminal.select_attachment(
        HISTORY,
        SelectionHit {
            screen_revision: u64::MAX,
            gesture: Gesture::Start,
            ..hit
        },
    );
    assert_eq!(
        selected(),
        "abc def\r\n",
        "stale press cannot replace selection"
    );
    terminal.forget_attachment_viewport(HISTORY);
    assert!(terminal.attachment_selection(HISTORY).is_none());
}

#[test]
fn output_between_press_and_drag_keeps_the_presented_text_under_the_pointer() {
    let (terminal, _input) = terminal(12, 3);
    output(&terminal, b"first\r\nsecond\r\nthird");
    let (_, history) = terminal.frame_for_attachment(LIVE, true);
    let hit = SelectionHit {
        col: 0,
        row: 1,
        right: false,
        gesture: Gesture::Start,
        scroll_offset: 0,
        screen_revision: history.screen_revision.unwrap(),
    };
    output(&terminal, b"\r\nfourth");
    terminal.select_attachment(LIVE, hit);
    terminal.frame_for_attachment(LIVE, true);
    output(&terminal, b"\r\nfifth");
    terminal.select_attachment(
        LIVE,
        SelectionHit {
            col: 5,
            right: true,
            gesture: Gesture::Extend,
            ..hit
        },
    );
    assert_eq!(
        terminal.attachment_selection(LIVE).as_deref(),
        Some("second")
    );
    assert!(terminal.attachment_selection(HISTORY).is_none());
    terminal.forget_attachment_viewport(LIVE);
    terminal.select_attachment(
        LIVE,
        SelectionHit {
            gesture: Gesture::Word,
            ..hit
        },
    );
    assert!(terminal.attachment_selection(LIVE).is_none());
}

#[test]
fn copy_cursor_and_search_reveal_do_not_move_the_live_view() {
    let (terminal, _input) = terminal(16, 3);
    output(&terminal, b"needle\r\nsecond\r\nthird\r\nfourth\r\nlast");
    let apply =
        |cmd, repeats, target| terminal.attachment_copy_command(HISTORY, cmd, repeats, target);
    apply(Copy::Start, 1, None);
    apply(Copy::HistoryTop, 1, None);
    apply(Copy::StartOfLine, 1, None);
    apply(Copy::CellSelection, 1, None);
    apply(Copy::Motion(CopyMotion::Right), 2, None);
    assert_eq!(
        terminal.attachment_selection(HISTORY).as_deref(),
        Some("nee")
    );
    apply(
        Copy::StartJump {
            forward: true,
            before: false,
        },
        1,
        None,
    );
    apply(Copy::CancelJump, 1, Some('l'));
    assert_eq!(
        terminal.attachment_selection(HISTORY).as_deref(),
        Some("needl")
    );
    assert!(terminal.attachment_selection(LIVE).is_none());
    assert_eq!(
        terminal.frame_for_attachment(LIVE, false).0.scroll_offset,
        0
    );
    apply(Copy::Close, 1, None);
    assert_eq!(
        terminal
            .frame_for_attachment(HISTORY, false)
            .0
            .scroll_offset,
        0
    );
    let mut search = terminal.begin_search();
    search.set_query("needle".into(), MatchType::CaseSensitive);
    let (frame, _) = terminal.attachment_search_frame(HISTORY, &mut search);
    assert_eq!(frame.scroll_offset, 2);
    assert_eq!(search.count(), 1);
    assert_eq!(search.visible_matches(&frame).next(), Some((0..=5, true)));
    assert_eq!(
        terminal.frame_for_attachment(LIVE, false).0.scroll_offset,
        0
    );
    terminal.clear_scrollback();
    terminal.attachment_search_frame(HISTORY, &mut search);
    assert_eq!(search.count(), 0);
}
