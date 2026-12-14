use super::*;
use crate::session_server::SessionKey;
use laztty_surface::{PIPE_ENV, PipeReply, PipeRequest, TOKEN_ENV};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn guest_commands_cannot_send_web_input_read_links_or_paste_desktop_contents() {
    use crate::{
        session_server::guest_can_request,
        session_wire::{Command, LinkPoint, Request},
    };
    for pane_request in [true, false] {
        for command in [
            Command::PasteClipboard,
            Command::Surface {
                pane: 2,
                id: 4,
                input: Input::Focus(true),
            },
        ] {
            let request = if pane_request {
                Request::PaneCommand {
                    pane_id: 2,
                    command,
                }
            } else {
                Request::Command {
                    layout: Some(1),
                    command,
                }
            };
            assert!(!guest_can_request(&request));
        }
    }
    assert!(!guest_can_request(&Request::LinkAt(LinkPoint {
        pane: 2,
        col: 0,
        row: 0,
        offset: 0,
        revision: 1,
        preceding: false
    })));
}

#[test]
fn select_pane_never_switches_another_windows_tab() {
    let views = [(1, false, true), (2, true, false), (3, true, true)];
    assert_eq!(select_view(views, Some(1)), Some(3));
    assert_eq!(select_view(views[..2].iter().copied(), Some(1)), None);
    assert_eq!(select_view(views[..2].iter().copied(), Some(2)), Some(2));
}

fn read(client: &mut BufReader<File>) -> PipeReply {
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn only_the_selecting_window_receives_the_document_focus() {
    let mut page = Document::new(23, CellSize { rows: 2, cols: 4 }, true);
    page.frame = Some(Frame {
        width: 32,
        height: 32,
        ..Frame::default()
    });
    assert!(page.focus_from(7, true));
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let a = page.snapshot(7, 1, None, &mut budget).unwrap();
    let b = page.snapshot(8, 1, None, &mut budget).unwrap();
    assert!(a.focused);
    assert!(!b.focused);
    assert_eq!(a.id, b.id);
    assert!(page.focus_from(8, true));
    assert!(!page.focus_from(7, false));
    assert!(!page.snapshot(7, 1, None, &mut budget).unwrap().focused);
    assert!(page.snapshot(8, 1, None, &mut budget).unwrap().focused);
    assert!(page.focus_from(8, false));
    assert!(!page.snapshot(8, 1, None, &mut budget).unwrap().focused);
}

#[test]
fn large_surfaces_share_a_budget_and_leave_room_for_smaller_pages() {
    let mut page = Document::new(
        1,
        CellSize {
            rows: 200,
            cols: 400,
        },
        true,
    );
    page.frame = Some(Frame {
        width: 3600,
        height: 3800,
        ..Frame::default()
    });
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    for pane in 1..=4 {
        assert!(page.snapshot(7, pane, None, &mut budget).is_some());
    }
    assert!(page.snapshot(7, 5, None, &mut budget).is_none());
    page.frame = Some(Frame {
        width: 80,
        height: 80,
        ..Frame::default()
    });
    assert!(page.snapshot(7, 6, None, &mut budget).is_some());
    page.frame = Some(Frame {
        width: 1,
        height: 1,
        png: "extended".into(),
        ..Frame::default()
    });
    assert!(page.snapshot(7, 7, None, &mut 5).is_none());
}

pub(super) fn request(
    pane: &mut Pane,
    terminal: &TerminalSession,
    path: &Path,
) -> (BufReader<File>, u64) {
    let env: BTreeMap<_, _> = pane.listener.child_env().into_iter().collect();
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&env[PIPE_ENV])
        .unwrap();
    let mut client = BufReader::new(pipe);
    let hello = PipeRequest::hello(env[TOKEN_ENV].clone());
    writeln!(
        client.get_mut(),
        "{}",
        serde_json::to_string(&hello).unwrap()
    )
    .unwrap();
    read(&mut client).into_ack().unwrap();
    let open = PipeRequest::open(path.to_path_buf(), CellSize { cols: 16, rows: 3 });
    writeln!(
        client.get_mut(),
        "{}",
        serde_json::to_string(&open).unwrap()
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while pane.form.is_none() {
        assert!(Instant::now() < until);
        pane.poll(terminal, (8, 16), &mut Vec::new(), 1);
        std::thread::sleep(Duration::from_millis(2));
    }
    let ticket = read(&mut client).into_ticket().unwrap();
    assert_eq!(
        terminal.inline_anchor(&ticket),
        laztty_core::InlineAnchor::Pending
    );
    (client, pane.form.as_ref().unwrap().document.id)
}

#[test]
fn caller_observes_exactly_one_result_even_when_frames_or_submissions_arrive_late() {
    let tmp = tempfile::tempdir().unwrap();
    let page = tmp.path().join("fixture.html");
    std::fs::write(&page, "<input>").unwrap();
    let terminal = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        80,
        24,
        || {},
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "form-test".into(),
            id: 1,
        },
        tx,
    );
    let mut panes = Surfaces::default();
    let mut env = Vec::new();
    Source::new(clipboard::Clipboard::default().source(), &wake, &mut env).bind(1, &mut panes);
    let pane = panes.0.get_mut(&1).unwrap();
    let (mut client, first) = request(pane, &terminal, &page);
    // Inject the host boundary, leaving this unit test independent of a desktop.
    pane.host_event(
        &terminal,
        HostEvent::Frame {
            id: first,
            frame: Frame::default(),
        },
    );
    let mut frame = Vec::new();
    let mut terminal_frame = crate::session_frame::test_frame();
    terminal_frame.inline_anchor = Some(laztty_core::InlineAnchor::Positioned { row: 0, col: 0 });
    panes.snapshots(
        7,
        1,
        &terminal_frame,
        &mut { laztty_core::MAX_FRAME_IMAGE_BYTES },
        &mut frame,
    );
    assert_eq!(frame[0].id, first);
    let pane = panes.0.get_mut(&1).unwrap();
    let submit = |id| HostEvent::Submitted {
        id,
        value: serde_json::json!({"answer":42}),
    };
    pane.host_event(&terminal, submit(first));
    assert_eq!(
        read(&mut client).into_event().unwrap(),
        serde_json::json!({"answer":42})
    );
    drop(client);
    let (mut next, second) = request(pane, &terminal, &page);
    assert_ne!(first, second);
    pane.host_event(&terminal, submit(first));
    pane.host_event(&terminal, HostEvent::Failed { id: first });
    assert_eq!(pane.form.as_ref().unwrap().document.id, second);
    assert!(pane.document_mut(second).unwrap().focus_from(7, true));
    panes.input(8, 1, second, Input::Cancel, &terminal).unwrap();
    assert!(panes.0[&1].form.is_some());
    panes.input(7, 1, second, Input::Cancel, &terminal).unwrap();
    assert!(matches!(read(&mut next),PipeReply::Error{error} if error.contains("cancelled")));
    let pane = panes.0.get_mut(&1).unwrap();
    let (mut last, _) = request(pane, &terminal, &page);
    pane.host_event(&terminal, HostEvent::Exited);
    assert!(matches!(read(&mut last),PipeReply::Error{error} if error.contains("exited")));
}
