use super::*;
use crate::session_wire::HistoryAction::{self, *};
use laztty_core::{CopyCommand, SelectionGesture, SelectionHit};

#[test]
fn attached_history_uses_the_real_pane_and_keeps_the_other_window_unchanged() {
    let h = Harness::new();
    let mut first = None;
    h.ok(
        &mut first,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    let pid = h.wait(&mut first, ready_pid);
    let mut other = None;
    h.ok(&mut other, Request::Attach { name: NAME.into() });
    let initial = h.snapshot(&mut first);
    let pane = initial.active;
    let layout = Some(initial.layout_revision);
    let screen_revision = initial.panes[0].screen_revision.unwrap();
    let row = screen(initial)
        .iter()
        .position(|line| line.starts_with("READY="))
        .unwrap() as i32;
    let send = |view: &mut Option<Attachment>, action: HistoryAction| {
        let command = Command::History { pane, action };
        let request = Request::Command { layout, command };
        h.server.request(view, request, std::process::id()).unwrap()
    };
    let select = |gesture, col, right| {
        Select(SelectionHit {
            gesture,
            col,
            row,
            right,
            scroll_offset: 0,
            screen_revision,
        })
    };
    send(&mut first, select(SelectionGesture::Start, 0, false));
    send(&mut first, select(SelectionGesture::Extend, 4, true));
    // A mapped interrupt can arrive before even one selection frame.
    let mut input = physical_q(KeyAction::Press);
    if let Input::Physical { event, .. } = &mut input {
        event.legacy_interrupt = true;
    }
    let request = Request::Command {
        layout: None,
        command: Command::Input {
            pane,
            input,
            follow_selection: false,
        },
    };
    assert!(
        matches!(h.server.request(&mut first, request, std::process::id()).unwrap(),
        Reply::CopiedOutput(text) if text == "READY")
    );
    assert!(
        matches!(send(&mut first, CopyOrInterrupt), Reply::CopiedOutput(text) if text == "READY")
    );
    assert!(matches!(send(&mut first, Copy), Reply::CopiedOutput(text) if text == "READY"));
    assert!(matches!(send(&mut other, Copy), Reply::Ok));
    let open = || Search {
        foreground: None,
        background: None,
    };
    send(&mut first, open());
    let bar = |view: &mut Option<Attachment>| {
        screen(h.snapshot(view))
            .into_iter()
            .find(|line| line.starts_with("Search: "))
    };
    assert!(bar(&mut first).unwrap().starts_with("Search: READY"));
    let mut frame = h
        .snapshot(&mut first)
        .panes
        .remove(0)
        .frame
        .into_frame()
        .unwrap();
    let (col, row) = frame.input_position.unwrap();
    assert_eq!(col, "Search: READY".len() as u16);
    frame.show_preedit_clause("語", 0, None, frame.cursor_bg);
    assert!(frame_rows(&frame)[usize::from(row)].starts_with("Search: READY語"));
    assert_eq!(frame.input_position, Some((col, row)));
    assert!(bar(&mut other).is_none());
    send(&mut first, ClearQuery);
    send(&mut first, Cycle);
    send(&mut first, Append("readyx".into()));
    send(&mut first, Backspace(1));
    send(
        &mut first,
        Step {
            newer: true,
            page: false,
        },
    );
    assert!(matches!(send(&mut first, Copy), Reply::CopiedOutput(text) if text == "READY"));
    send(&mut first, Close);
    assert!(bar(&mut first).is_none());
    assert_eq!(ready_pid(h.snapshot(&mut other)), Some(pid));
    let motion = |command| CopyMode {
        command,
        repeats: 1,
        target: None,
    };
    send(&mut first, motion(CopyCommand::Start));
    send(&mut first, motion(CopyCommand::HistoryTop));
    send(&mut first, motion(CopyCommand::LineSelection));
    assert!(matches!(send(&mut first, Yank), Reply::CopiedOutput(_)));
    send(&mut first, ClearScrollback);
    assert_eq!(h.snapshot(&mut first).panes[0].history_rows, 0);
    h.ok(&mut first, Request::Close { name: NAME.into() });
}
