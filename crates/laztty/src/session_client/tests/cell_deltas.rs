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
    write(&mut server, initial);
    ready.recv_timeout(TIMEOUT).unwrap();
    // Leave revision 10 waiting in the GUI as revision 11 arrives with the
    // wrong base. The receiving thread must not replace it or lose its events.
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(10),
            resync: false
        }
    ));
    let mut new = old;
    new.cells_mut()[3].text = "修正".into();
    write(
        &mut server,
        reply(&new, 11, Some((&base, 9)), Some("resync")),
    );
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(11),
            resync: true
        }
    ));

    assert!(matches!(
        &lock_or_recover(&window.window.state).latest,
        Some(Ok(WindowUpdate::Snapshot(snapshot))) if snapshot.revision == 10
    ));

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
