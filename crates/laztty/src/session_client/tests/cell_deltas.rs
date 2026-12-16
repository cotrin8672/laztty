use super::*;
use crate::session_frame::{CELL_CACHE_BYTES, EncodedCells, WireFrame, test_frame};
use crate::session_wire::PaneFrame;
use laztty_core::Frame;

fn reply(
    frame: &Frame,
    revision: u64,
    base: Option<(&EncodedCells, u64)>,
    event: Option<&str>,
) -> WindowReply {
    let mut wire = WireFrame::encode_for_view(
        frame,
        &mut 0,
        base.map(|(cells, _)| cells),
        None,
        &mut Vec::new(),
        base.map(|(_, rev)| rev),
    )
    .unwrap();
    wire.cache_cells = true;
    WindowReply {
        link: None,
        dnd: vec![],
        view: Reply::Snapshot(Snapshot {
            surfaces: vec![],
            revision,
            layout_revision: 31,
            grid: (frame.cols, frame.rows),
            active: 7,
            tab: 0,
            tabs: 1,
            labels: vec![],
            panes: vec![PaneFrame {
                id: 7,
                rect: [0, 0, frame.cols, frame.rows],
                frame: wire,
                history_rows: 260,
                screen_revision: Some(revision),
            }],
            dormant: vec![],
            scroll_ack: None,
            shell_events: event
                .into_iter()
                .map(|value| PaneEvent {
                    pane_id: 7,
                    event: ShellEvent::UserVarSet {
                        name: "v".into(),
                        value: value.into(),
                    },
                })
                .collect(),
        }),
        clipboard: None,
        copied: None,
        notice: None,
        clipboard_read: None,
        program_prompt: None,
    }
}

#[test]
fn current_client_recovers_full_cells_without_losing_events_or_advancing_the_display() {
    let (client, mut server) = negotiate(
        None,
        vec![
            wire::FEATURE_BINARY_WIRE.into(),
            wire::FEATURE_CELL_DELTAS.into(),
        ],
    );
    wire::write_with(&mut server, &Reply::Ok, WireCodec::Binary).unwrap();
    let (window, ready) = start_window(client);
    let read = |server: &mut TcpStream| wire::read_with(server, WireCodec::Binary).unwrap();
    let write = |server: &mut TcpStream, reply| {
        wire::write_window(
            &Mutex::new(server),
            WireCodec::Binary,
            wire::Lane::View,
            &reply,
        )
        .unwrap()
    };
    assert!(matches!(read(&mut server), Request::StartWindow));
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: None,
            resync: false
        }
    ));

    let mut old = test_frame();
    old.images.clear();
    old.next_image_frame = None;
    let initial = reply(&old, 10, None, Some("old"));
    let Reply::Snapshot(snapshot) = &initial.view else {
        unreachable!()
    };
    let mut budget = CELL_CACHE_BYTES;
    let base = snapshot.panes[0]
        .frame
        .cache_encoded_cells(old.clone(), None, &mut budget)
        .unwrap();
    // This command is written after the initial poll and before the poll
    // that will get a patch it cannot apply.
    window
        .send(Command::FocusDirection(laztty_session::Direction::Right))
        .unwrap();
    assert!(matches!(
        read(&mut server),
        Request::Command {
            command: Command::FocusDirection(_),
            ..
        }
    ));
    write(&mut server, initial);
    ready.recv_timeout(TIMEOUT).unwrap();
    // Leave revision 10 waiting in the GUI. The receiving thread must not
    // replace it, lose its events, or acknowledge the new selection as visible.
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(10),
            resync: false
        }
    ));
    let mut new = old;
    new.cells_mut()[3].text = "修正".into();
    let mut bad = reply(&new, 11, Some((&base, 10)), Some("resync"));
    let Reply::Snapshot(snapshot) = &mut bad.view else {
        unreachable!()
    };
    let mut frame = serde_json::to_value(&snapshot.panes[0].frame).unwrap();
    frame["cell_delta"]["shift"] = serde_json::json!(2);
    snapshot.panes[0].frame = serde_json::from_value(frame).unwrap();
    write(&mut server, bad);
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(11),
            resync: true
        }
    ));

    {
        let state = lock_or_recover(&window.window.state);
        assert_eq!(state.polled_selections, 1);
        assert_eq!(state.latest_selections, 0);
        assert!(matches!(
            &state.latest,
            Some(Ok(WindowUpdate::Snapshot(snapshot))) if snapshot.revision == 10
        ));
    }
    assert!(window.selection_pending());

    let full = reply(&new, 11, None, Some("new"));
    let Reply::Snapshot(snapshot) = &full.view else {
        unreachable!()
    };
    let mut budget = CELL_CACHE_BYTES;
    let base = snapshot.panes[0]
        .frame
        .cache_encoded_cells(new.clone(), None, &mut budget)
        .unwrap();
    write(&mut server, full);
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(11),
            resync: false
        }
    ));
    new.cells_mut()[4].text = "!".into();
    write(
        &mut server,
        reply(&new, 12, Some((&base, 11)), Some("delta")),
    );
    ready.recv_timeout(TIMEOUT).unwrap();

    let WindowUpdate::Snapshot(mut snapshot) = window.take_update().unwrap().unwrap() else {
        panic!("expected recovered snapshot");
    };
    assert_eq!(snapshot.revision, 12);
    assert!(!window.selection_pending());
    let events: Vec<_> = snapshot
        .shell_events
        .into_iter()
        .map(|event| {
            let ShellEvent::UserVarSet { value, .. } = event.event else {
                panic!("unexpected event")
            };
            value
        })
        .collect();
    assert_eq!(events, ["old", "resync", "new", "delta"]);
    assert_eq!(
        snapshot.panes.remove(0).frame.into_frame().unwrap().cells,
        new.cells
    );
}

#[test]
fn unchanged_reply_cannot_confirm_an_unrecovered_view() {
    let mut f = test_frame();
    f.images.clear();
    f.next_image_frame = None;
    let full = reply(&f, 1, None, None);
    let Reply::Snapshot(snapshot) = full.view else {
        unreachable!()
    };
    let mut budget = CELL_CACHE_BYTES;
    let base = snapshot.panes[0]
        .frame
        .cache_encoded_cells(f.clone(), None, &mut budget)
        .unwrap();
    let patch = reply(&f, 2, Some((&base, 1)), None);
    let mut receiver = WindowReceiver::new(WireCodec::Binary, true);
    assert_eq!(receiver.resolve(patch.view).unwrap().resync, Some(2));
    assert!(receiver.resolve(Reply::Unchanged).is_err());
}
