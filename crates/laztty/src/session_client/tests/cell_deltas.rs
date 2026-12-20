use super::*;
use crate::session_frame::{
    CELL_CACHE_BYTES, EncodedCells, WireFrame, WireImageMetaCache, WireImageSent, test_frame,
};
use crate::session_wire::PaneFrame;
use laztty_terminal_api::Frame;

fn reply(
    frame: &Frame,
    revision: u64,
    base: Option<(&EncodedCells, u64)>,
    images: &WireImageMetaCache,
    event: Option<&str>,
) -> (WindowReply, Vec<WireImageSent>) {
    let mut sent = Vec::new();
    let mut remaining_images = laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
    let mut wire = WireFrame::encode_for_view(
        frame,
        &mut remaining_images,
        base.map(|(cells, _)| cells),
        Some(images),
        &mut sent,
        base.map(|(_, rev)| rev),
    )
    .unwrap();
    wire.cache_cells = true;
    let reply = WindowReply {
        link: None,
        dnd: vec![],
        view: Reply::Snapshot(Snapshot {
            surfaces: vec![],
            legacy_webview_offer: false,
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
    };
    (reply, sent)
}

fn pane(reply: &WindowReply) -> &WireFrame {
    let Reply::Snapshot(snapshot) = &reply.view else {
        panic!("expected a snapshot fixture");
    };
    &snapshot.panes[0].frame
}

fn cell_base(reply: &WindowReply, frame: &Frame) -> EncodedCells {
    let mut budget = CELL_CACHE_BYTES;
    pane(reply)
        .cache_encoded_cells(frame.clone(), None, &mut budget)
        .unwrap()
}

fn base_revision(reply: &WindowReply) -> Option<u64> {
    serde_json::to_value(pane(reply)).unwrap()["cell_delta"]["base"].as_u64()
}

fn assert_update(window: &WindowConnection, revision: u64, expected: &Frame, events: &[&str]) {
    let WindowUpdate::Snapshot(mut snapshot) = window.take_update().unwrap().unwrap() else {
        panic!("expected a snapshot at revision {revision}");
    };
    assert_eq!(snapshot.revision, revision);
    let values: Vec<_> = snapshot
        .shell_events
        .into_iter()
        .map(|event| {
            assert_eq!(event.pane_id, 7);
            let ShellEvent::UserVarSet { value, .. } = event.event else {
                panic!("unexpected shell event");
            };
            value
        })
        .collect();
    assert_eq!(values, events);

    let got = snapshot.panes.remove(0).frame.into_frame().unwrap();
    assert_eq!(got.cells, expected.cells);
    assert_eq!(got.images.len(), expected.images.len());
    for (got, expected) in got.images.iter().zip(&expected.images) {
        assert_eq!(got.image.id, expected.image.id);
        assert_eq!(got.image.generation, expected.image.generation);
        assert_eq!(got.image.rgba, expected.image.rgba);
        assert_eq!(got.offset, expected.offset);
    }
}

#[test]
fn current_client_recovers_full_cells_with_already_received_images() {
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
    old.next_image_frame = None;
    let mut images = WireImageMetaCache::default();
    let (initial, sent) = reply(&old, 10, None, &images, Some("old"));
    assert!(!sent.is_empty() && sent.iter().all(|image| !image.cached));
    let base = cell_base(&initial, &old);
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
    images.touch_or_confirm(&sent);

    let mut new = old;
    new.cells_mut()[3].text = "修正".into();
    for placement in &mut new.images {
        placement.image.generation += 1;
        placement.image.rgba = Arc::from([10, 20, 30, 255, 40, 50, 60, 128]);
    }

    // The image generation is new, but the cell delta refers to a stale base.
    let (stale, sent) = reply(&new, 11, Some((&base, 9)), &images, Some("resync"));
    assert_eq!(base_revision(&stale), Some(9));
    assert!(!sent.is_empty() && sent.iter().all(|image| !image.cached));
    assert!(pane(&stale).image_byte_count() > 0);
    write(&mut server, stale);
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

    // The failed cell update still acknowledged receipt of the new pixels.
    // Recover with full cells and image references only, at the same revision.
    images.touch_or_confirm(&sent);
    let (full, cached) = reply(&new, 11, None, &images, Some("new"));
    assert_eq!(base_revision(&full), None);
    assert!(!cached.is_empty() && cached.iter().all(|image| image.cached));
    assert_eq!(pane(&full).image_byte_count(), 0);
    let base = cell_base(&full, &new);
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
    assert_update(&window, 11, &new, &["old", "resync", "new"]);
    assert!(!window.selection_pending());

    images.touch_or_confirm(&cached);
    new.cells_mut()[4].text = "!".into();
    new.images[0].offset = [8, 9];
    let (delta, cached) = reply(&new, 12, Some((&base, 11)), &images, Some("delta"));
    assert_eq!(base_revision(&delta), Some(11));
    assert!(!cached.is_empty() && cached.iter().all(|image| image.cached));
    assert_eq!(pane(&delta).image_byte_count(), 0);
    write(&mut server, delta);
    ready.recv_timeout(TIMEOUT).unwrap();
    assert_update(&window, 12, &new, &["delta"]);
    assert!(matches!(
        read(&mut server),
        Request::PollCells {
            after: Some(12),
            resync: false
        }
    ));
}

#[test]
fn unchanged_reply_cannot_confirm_an_unrecovered_view() {
    let mut f = test_frame();
    f.images.clear();
    f.next_image_frame = None;
    let images = WireImageMetaCache::default();
    let (full, _) = reply(&f, 1, None, &images, None);
    let base = cell_base(&full, &f);
    let (patch, _) = reply(&f, 2, Some((&base, 1)), &images, None);
    let mut receiver = WindowReceiver::new(WireCodec::Binary, true);
    assert_eq!(receiver.resolve(patch.view).unwrap().resync, Some(2));
    assert!(receiver.resolve(Reply::Unchanged).is_err());
}
