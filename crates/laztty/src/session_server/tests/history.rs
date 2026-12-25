use super::*;
use crate::session_wire::HistoryAction::{self, *};
use laztty_core::{CopyCommand, SelectionGesture, SelectionHit};

fn start(scope: Scope) -> (Harness, Option<Attachment>, u32, Snapshot) {
    let mut h = Harness::new();
    h.server.scope = scope;
    let mut view = None;
    h.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    let pid = h.wait(&mut view, ready_pid);
    let initial = h.snapshot(&mut view);
    (h, view, pid, initial)
}

fn open() -> HistoryAction {
    Search {
        foreground: None,
        background: None,
    }
}

fn bar(snapshot: Snapshot) -> Option<String> {
    screen(snapshot)
        .into_iter()
        .find(|line| line.starts_with("Search: "))
}

#[test]
fn pane_commands_and_history_respect_tab_changes_and_late_search_close() {
    let (h, mut view, _, first) = start(Scope::Logon);
    h.command(&mut view, Some(first.layout_revision), Command::NewTab);
    h.wait(&mut view, ready_pid);
    let second = h.snapshot(&mut view);
    let pane = second.active;
    assert_ne!(pane, first.active);
    h.command(
        &mut view,
        None,
        Command::Input {
            pane,
            input: Input::Focus(true),
            follow_selection: false,
        },
    );
    // Give the pane keyboard focus but withhold desktop focus. The accepted
    // request reaches the clipboard guard without reading the system clipboard.
    let paste = |pane_id| Request::PaneCommand {
        pane_id,
        command: Command::PasteClipboard,
    };
    h.ok(&mut view, paste(first.active));
    let mut reject = |request| {
        h.server
            .request(&mut view, request, std::process::id())
            .err()
            .unwrap()
            .to_string()
    };
    assert_eq!(reject(paste(pane)), "paste requires a focused pane");
    let history = |pane, action| Command::History { pane, action };
    assert_eq!(
        reject(Request::Command {
            layout: None,
            command: history(first.active, Copy),
        }),
        "pane is not visible"
    );

    h.command(&mut view, None, history(pane, open()));
    h.command(&mut view, None, history(pane, Append("removed".into())));
    assert!(
        bar(h.snapshot(&mut view))
            .unwrap()
            .starts_with("Search: removed")
    );
    h.command(
        &mut view,
        Some(second.layout_revision),
        Command::ClosePane(pane),
    );
    assert_eq!(h.snapshot(&mut view).active, first.active);
    h.command(&mut view, None, history(pane, Close));
    assert!(bar(h.snapshot(&mut view)).is_none());
    h.command(&mut view, None, history(first.active, open()));
    h.command(
        &mut view,
        None,
        history(first.active, Append("kept".into())),
    );
    h.command(&mut view, None, history(pane, Close));
    assert!(
        bar(h.snapshot(&mut view))
            .unwrap()
            .starts_with("Search: kept")
    );
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn window_link_queries_follow_the_visible_frame_and_shared_windows_cannot_paste() {
    let url = "https://example.org/index";
    let file_uri = "file:///C:/report.pdf";
    // NewTab updates the session's last selected tab. Start each transport
    // on its own session so attaching does not inherit the other view's tab.
    for (scope, host_desktop, file_allowed) in [
        (Scope::SshShare, false, false),
        (Scope::SshShare, true, false),
        (Scope::Logon, false, false),
        (Scope::Logon, true, true),
    ] {
        let (h, mut view, _, initial) = start(scope);
        let pane = initial.active;
        let ack = format!("ACK[{url}]");
        let file_ack = format!("ACK[{file_uri}]");
        h.enter_line(&mut view, pane, url);
        h.enter_line(&mut view, pane, file_uri);
        let (point, file_point) = h.wait(&mut view, |snapshot| {
            let revision = snapshot.panes[0].screen_revision?;
            let lines = screen(snapshot);
            let position = |text: &str| {
                let row = lines.iter().position(|line| line == text)?;
                Some(wire::LinkPoint {
                    pane,
                    col: 4,
                    row: row as i32,
                    offset: 0,
                    revision,
                    preceding: false,
                })
            };
            Some((position(&ack)?, position(&file_ack)?))
        });
        let server = &h.server;
        let attachment = server
            .attach_as(server.get(NAME).unwrap(), false, host_desktop)
            .unwrap();
        thread::scope(|threads| {
            let (mut pipe, mut client) = session_pipe::tests::window_test_pair();
            threads.spawn(move || {
                let _ = server.serve_window(&mut pipe, &attachment);
            });
            let mut reader = laztty_wire::WindowReader::default();
            let mut query = |request| -> wire::WindowReply {
                wire::write_with(&mut client, &request, wire::WireCodec::Binary).unwrap();
                wire::write_with(
                    &mut client,
                    &Request::PollCells {
                        after: None,
                        resync: true,
                    },
                    wire::WireCodec::Binary,
                )
                .unwrap();
                reader
                    .read(
                        &mut client,
                        wire::WireCodec::Binary,
                        wire::WindowPush::is_asset,
                        |_| panic!("unexpected WebView push"),
                    )
                    .unwrap()
            };
            if scope == Scope::SshShare {
                let paste = query(Request::Command {
                    layout: None,
                    command: Command::PasteClipboard,
                });
                assert_eq!(
                    paste.notice.as_deref(),
                    Some("desktop clipboard paste is local only")
                );
            }
            let link = query(Request::LinkAt(point));
            let result = link.link.unwrap();
            assert_eq!(result.point, point);
            let start = usize::try_from(point.row).unwrap() * usize::from(initial.grid.0) + 4;
            assert_eq!(
                result.link,
                Some((url.into(), start..=start + url.len() - 1))
            );
            let file = query(Request::LinkAt(file_point)).link.unwrap();
            assert_eq!(file.point, file_point);
            assert_eq!(
                file.link.as_ref().map(|(url, _)| url.as_str()),
                file_allowed.then_some(file_uri)
            );
            let stale = wire::LinkPoint {
                revision: initial.panes[0].screen_revision.unwrap(),
                ..point
            };
            assert_ne!(stale.revision, point.revision);
            let delayed = query(Request::LinkAt(stale)).link.unwrap();
            assert_eq!(delayed.point, stale);
            assert!(delayed.link.is_none());
            let changed = query(Request::Command {
                layout: Some(initial.layout_revision),
                command: Command::NewTab,
            });
            assert!(matches!(changed.view, Reply::Snapshot(s) if s.active != pane));
            let hidden = query(Request::LinkAt(point)).link.unwrap();
            assert_eq!(hidden.point, point);
            assert!(hidden.link.is_none());
            // The same point still resolves in the original view.
            let original = view.as_ref().unwrap();
            assert!(
                original
                    .session
                    .link_at(original.id, point, scope == Scope::Logon)
                    .is_some()
            );
        });
        h.ok(&mut view, Request::Close { name: NAME.into() });
    }
}

#[test]
fn attached_history_uses_the_real_pane_and_keeps_the_other_window_unchanged() {
    let (h, mut first, pid, initial) = start(Scope::Logon);
    let mut other = None;
    h.ok(&mut other, Request::Attach { name: NAME.into() });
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
    // Only the first window selected text. The same action in the other
    // window must deliver one ETX to the child, even with both views attached.
    assert!(matches!(send(&mut other, CopyOrInterrupt), Reply::Ok));
    h.enter_line(&mut other, pane, "");
    h.wait(&mut other, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "ACK[<ETX>]")
            .then_some(())
    });
    send(&mut first, open());
    assert!(
        bar(h.snapshot(&mut first))
            .unwrap()
            .starts_with("Search: READY")
    );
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
    assert!(bar(h.snapshot(&mut other)).is_none());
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
    assert!(bar(h.snapshot(&mut first)).is_none());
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
