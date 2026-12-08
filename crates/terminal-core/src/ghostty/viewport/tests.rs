use super::*;
use crate::{Shared, Size};
use std::{
    fmt::Write,
    sync::{Arc, Mutex, mpsc},
};

const HISTORY: u64 = 1;
const LIVE: u64 = 2;

fn terminal(cols: u16, rows: u16) -> (TerminalSession, mpsc::Receiver<Vec<u8>>) {
    let (writer, input) = mpsc::channel();
    let terminal = TerminalSession {
        #[cfg(windows)]
        interrupt: None,
        shared: Arc::new(Shared {
            screen: Mutex::new(Screen::new(Size::new(cols, rows).unwrap()).unwrap()),
            notify: Box::new(|_| ()),
            pending: Default::default(),
            output_interval_ns: Default::default(),
            input_revision: Default::default(),
            ended: Default::default(),
        }),
        master: Default::default(),
        writer,
        killer: Default::default(),
    };
    (terminal, input)
}

fn output(terminal: &TerminalSession, bytes: &[u8]) {
    terminal.shared.screen.lock().unwrap().write_output(bytes);
}

fn command_result(terminal: &TerminalSession, text: &str) {
    output(
        terminal,
        format!("\x1b]133;A\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07{text}\r\n\x1b]133;D;0\x07")
            .as_bytes(),
    );
}

fn first_row(frame: &Frame) -> String {
    frame.cells[..usize::from(frame.cols)]
        .iter()
        .map(|cell| cell.text.as_str())
        .collect()
}

fn copy_at(
    terminal: &TerminalSession,
    frame: &Frame,
    history: &FrameHistory,
    row: i32,
) -> Option<String> {
    terminal.command_output_from_frame(0, row, frame.scroll_offset as u32, history.screen_revision?)
}

#[test]
fn attachments_keep_their_rendered_and_copy_positions_across_output_and_reflow() {
    let (terminal, _) = terminal(20, 2);
    for text in ["one-long-value", "two", "three", "four-long-value"] {
        command_result(&terminal, text);
    }
    assert!(terminal.scroll_attachment_for_frame(HISTORY, 1.5, false));
    let (old, old_history) = terminal.frame_for_attachment(HISTORY, true);
    let (live, live_history) = terminal.frame_for_attachment(LIVE, true);
    assert_eq!((old.scroll_offset, old.scroll_fraction), (1, 0.5));
    assert_eq!((live.scroll_offset, live.scroll_fraction), (0, 0.));
    assert_eq!(old.preceding.as_ref().unwrap().cells[0].text, "t");
    assert_eq!(
        copy_at(&terminal, &old, &old_history, -1).as_deref(),
        Some("three")
    );
    assert_eq!(
        copy_at(&terminal, &live, &live_history, 0).as_deref(),
        Some("four-long-value")
    );

    command_result(&terminal, "five");
    let (history, info) = terminal.frame_for_attachment(HISTORY, true);
    assert_eq!((history.scroll_offset, history.scroll_fraction), (3, 0.5));
    assert_eq!(first_row(&history), first_row(&old));
    assert_eq!(
        copy_at(&terminal, &history, &info, -1).as_deref(),
        Some("three")
    );
    assert_eq!(copy_at(&terminal, &old, &old_history, -1), None);
    assert_eq!(
        first_row(&terminal.frame_for_attachment(LIVE, true).0),
        "five"
    );

    {
        let mut screen = terminal.shared.screen.lock().unwrap();
        screen.ghostty.resize(Size::new(8, 2).unwrap()).unwrap();
        screen.revision = screen.revision.wrapping_add(1);
    }
    let (reflowed, info) = terminal.frame_for_attachment(HISTORY, true);
    assert_eq!((reflowed.scroll_offset, reflowed.scroll_fraction), (4, 0.5));
    assert_eq!(first_row(&reflowed), first_row(&old));
    assert_eq!(
        copy_at(&terminal, &reflowed, &info, -1).as_deref(),
        Some("three")
    );
    assert_eq!(
        first_row(&terminal.frame_for_attachment(LIVE, true).0),
        "five"
    );
    assert_eq!(terminal.frame_with_overscan(false).scroll_offset, 0);
}

#[test]
fn attached_history_resumes_after_alternate_screen_and_freezes_during_synchronized_output() {
    let (terminal, input) = terminal(12, 2);
    output(&terminal, b"A\r\nB\r\nC\r\nD\r\nE");
    assert!(terminal.scroll_attachment_for_frame(HISTORY, 1.25, false));
    assert_eq!(
        first_row(&terminal.frame_for_attachment(HISTORY, true).0),
        "C"
    );
    output(&terminal, b"\x1b[?1049h\x1b[HALT");
    assert_eq!(
        first_row(&terminal.frame_for_attachment(HISTORY, true).0),
        "ALT"
    );
    assert!(!terminal.scroll_attachment_by_lines(HISTORY, 1));
    let ((), followed) = terminal
        .follow_attachment_after_input(HISTORY, || terminal.text("q"))
        .unwrap();
    assert!(!followed);
    assert_eq!(input.try_recv().unwrap(), b"q");
    output(&terminal, b"\x1b[?1049l");
    assert_eq!(
        first_row(&terminal.frame_for_attachment(HISTORY, true).0),
        "C"
    );

    output(&terminal, b"\x1b[?2026h\r\nF");
    let (held, held_info) = terminal.frame_for_attachment(HISTORY, true);
    assert_eq!(first_row(&held), "C");
    assert_eq!(held.preceding.unwrap().cells[0].text, "B");
    assert_eq!(held.scroll_fraction, 0.25);
    let (live, live_info) = terminal.frame_for_attachment(LIVE, true);
    assert_eq!(first_row(&live), "D");
    assert!(live.preceding.is_none());
    assert!(held_info.screen_revision.is_none() && live_info.screen_revision.is_none());

    output(&terminal, b"\x1b[?2026l");
    assert_eq!(
        terminal.frame_for_attachment(HISTORY, true).0.scroll_offset,
        2
    );
    assert_eq!(first_row(&terminal.frame_for_attachment(LIVE, true).0), "E");
}

#[test]
fn evicted_attachment_clamps_to_history_and_input_returns_only_its_window_to_live() {
    let (terminal, input) = terminal(12, 2);
    output(&terminal, b"A\r\nB\r\nC\r\nD");
    assert!(terminal.scroll_attachment_by_lines(HISTORY, 1));
    let mut log = String::new();
    for index in 0..11_000 {
        write!(log, "\r\nrow-{index:05}").unwrap();
    }
    output(&terminal, log.as_bytes());
    let (oldest, info) = terminal.frame_for_attachment(HISTORY, true);
    assert_eq!(oldest.scroll_offset, info.rows as usize);
    assert!(first_row(&oldest).starts_with("row-"));
    assert!(terminal.scroll_attachment_by_lines(LIVE, 1));

    let ((), followed) = terminal
        .follow_attachment_after_input(LIVE, || terminal.text(""))
        .unwrap();
    assert!(!followed);
    assert_eq!(terminal.frame_for_attachment(LIVE, true).0.scroll_offset, 1);
    let ((), followed) = terminal
        .follow_attachment_after_input(LIVE, || terminal.text("x"))
        .unwrap();
    assert!(followed);
    assert_eq!(input.try_recv().unwrap(), b"x");
    assert_eq!(terminal.frame_for_attachment(LIVE, true).0.scroll_offset, 0);
    assert_eq!(
        terminal.frame_for_attachment(HISTORY, true).0.scroll_offset,
        oldest.scroll_offset
    );

    output(&terminal, b"\x1b[3J\r\nnew00\r\nnew01\r\nnew02");
    assert_eq!(
        terminal.frame_for_attachment(HISTORY, true).0.scroll_offset,
        0
    );
}
