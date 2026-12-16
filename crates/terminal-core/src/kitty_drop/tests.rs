use super::*;
use crate::{Screen, Size, control_strings::ControlStrings};
use base64::{Engine as _, engine::general_purpose::STANDARD};

const POINT: KittyDropPosition = KittyDropPosition {
    col: 2,
    row: 3,
    x: 19,
    y: 38,
};
const LOCAL: &str = "1:local";

fn request(state: &mut KittyDrop, metadata: &str, payload: &[u8]) -> Option<String> {
    state
        .command(DropRequest::parse(metadata.as_bytes(), payload).unwrap())
        .map(|response| String::from_utf8(response).unwrap())
}

fn input(state: &mut KittyDrop, owner: u64, input: DndInput) -> (KittyDropStatus, String) {
    let (status, replies) = state.input(owner, input);
    (status, String::from_utf8(replies.concat()).unwrap())
}

fn hover(mimes: &[&str], operations: u8) -> DndInput {
    DndInput::Hover {
        hover: 1,
        position: POINT,
        mimes: mimes.iter().map(|mime| mime.to_string()).collect(),
        operations,
    }
}

fn drop_input(mimes: &[&str], operations: u8) -> DndInput {
    DndInput::Drop {
        transfer: 2,
        position: POINT,
        mimes: mimes.iter().map(|mime| mime.to_string()).collect(),
        operations,
        machine: LOCAL.into(),
    }
}

fn records(text: &str) -> Vec<&str> {
    text.split_terminator("\x1b\\").collect()
}

#[test]
fn osc72_waits_for_st_and_answers_once_before_device_attributes() {
    let mut screen = Screen::new(Size::new(80, 24).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    for byte in b"\x1b]72;t=q:i=42\x1b" {
        controls.advance(&mut screen, &[*byte]);
    }
    assert!(screen.take_replies().is_empty());
    controls.advance(&mut screen, b"\\\x1b[c");
    let replies = screen.take_replies();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], b"\x1b]72;t=q:i=42;\x1b\\");
    assert!(replies[1].starts_with(b"\x1b[?"));

    controls.advance(&mut screen, b"\x1b]72;t=a\x1bX\x1b]72;t=a\x18");
    assert_eq!(
        screen.kitty_drop.input(0, hover(&[URI_LIST], 1)).0,
        KittyDropStatus::Disabled
    );
}

#[test]
fn a_user_drop_is_required_after_operation_and_mime_negotiation() {
    let mut state = KittyDrop::default();
    assert!(request(&mut state, "t=a:x=1", b"1:foreign-machine").is_none());
    assert_eq!(
        input(&mut state, 0, hover(&[URI_LIST], 3)).0,
        KittyDropStatus::Disabled
    );
    // Unknown keys are ignored as the specification requires.
    request(&mut state, "t=a:i=4:Z=9", b"");
    let (status, first) = input(&mut state, 0, hover(&[URI_LIST, "text/plain"], 3));
    assert_eq!(status, KittyDropStatus::Reject);
    assert_eq!(
        first,
        "\x1b]72;t=m:x=2:y=3:X=19:Y=38:o=3:i=4;text/uri-list text/plain\x1b\\"
    );
    assert!(
        request(&mut state, "t=r:x=1", b"")
            .unwrap()
            .contains("t=R:x=1:i=4;EPERM")
    );
    request(&mut state, "t=m:o=1", b"image/png");
    assert_eq!(
        state.input(0, hover(&[URI_LIST, "text/plain"], 3)).0,
        KittyDropStatus::Reject
    );
    request(&mut state, "t=m:o=1:i=5", b"text/uri-list");
    assert_eq!(
        state.input(0, hover(&[URI_LIST, "text/plain"], 3)).0,
        KittyDropStatus::Reject
    );
    request(&mut state, "t=m:o=2:i=4", b"text/uri-list");
    assert!(matches!(
        state.take_events().last(),
        Some((
            0,
            DndEvent::DropStatus {
                hover: 1,
                status: KittyDropStatus::Move
            }
        ))
    ));
    assert_eq!(
        state.input(0, hover(&[URI_LIST, "text/plain"], 3)).0,
        KittyDropStatus::Move
    );
    // The OS no longer allows a move: only the operation is reported again.
    let (status, update) = input(&mut state, 0, hover(&[URI_LIST, "text/plain"], 1));
    assert_eq!(status, KittyDropStatus::Reject);
    assert_eq!(update, "\x1b]72;t=m:x=2:y=3:X=19:Y=38:o=1:i=4;\x1b\\");
    assert_eq!(
        input(&mut state, 0, DndInput::Leave).1,
        "\x1b]72;t=m:x=-1:y=-1:i=4;\x1b\\"
    );
    assert_eq!(
        state.input(0, drop_input(&[URI_LIST], 3)).0,
        KittyDropStatus::Reject
    );
    request(&mut state, "t=A", b"");
    assert_eq!(
        state.input(0, hover(&[URI_LIST], 3)).0,
        KittyDropStatus::Disabled
    );
}

#[test]
fn resetting_a_hover_revokes_copy_for_its_owner() {
    for cancel in [Some("t=A:i=4"), Some("t=a:i=5"), None] {
        let mut state = KittyDrop::default();
        request(&mut state, "t=a:i=4", b"");
        state.input(7, hover(&[URI_LIST], 1));
        state.take_events();
        request(&mut state, "t=m:o=1:i=4", URI_LIST.as_bytes());
        if let Some(command) = cancel {
            request(&mut state, command, b"");
        } else {
            state.reset_transfer();
        }
        let statuses = state
            .take_events()
            .into_iter()
            .map(|(owner, event)| {
                let DndEvent::DropStatus { hover, status } = event else {
                    panic!("unexpected event: {event:?}");
                };
                (owner, hover, status)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            [
                (7, 1, KittyDropStatus::Copy),
                (7, 1, KittyDropStatus::Reject)
            ],
            "{cancel:?}"
        );
    }
}

fn dropped(state: &mut KittyDrop, machine: Option<&str>) -> u64 {
    request(state, "t=a:i=4", b"text/uri-list");
    if let Some(machine) = machine {
        request(state, "t=a:x=1", machine.as_bytes());
    }
    state.input(0, hover(&[URI_LIST, "text/plain"], 3));
    // The answer arrives in two chunks, with a query between them.
    request(state, "t=m:o=1:m=1:i=4", b"text/uri-");
    assert!(request(state, "t=q:i=7", b"").unwrap().contains("t=q:i=7"));
    request(state, "m=0:i=4", b"list");
    let (status, event) = input(state, 0, drop_input(&[URI_LIST, "text/plain"], 3));
    assert_eq!(status, KittyDropStatus::Copy);
    assert_eq!(
        event,
        "\x1b]72;t=M:x=2:y=3:X=19:Y=38:o=1:i=4;text/uri-list text/plain\x1b\\"
    );
    state.take_events();
    state.generation
}

#[test]
fn drop_reads_are_forwarded_and_answered_in_complete_encoded_chunks() {
    let mut state = KittyDrop::default();
    let generation = dropped(&mut state, Some("1:remote"));
    assert!(input(&mut state, 0, DndInput::Leave).1.is_empty());
    assert!(
        request(&mut state, "t=r:x=1:i=5", b"")
            .unwrap()
            .contains(";EPERM")
    );
    // A file entry needs the URI list first, and indexes must exist.
    assert!(
        request(&mut state, "t=r:x=1:y=1", b"")
            .unwrap()
            .contains(";EINVAL")
    );
    assert!(
        request(&mut state, "t=r:x=3", b"")
            .unwrap()
            .contains(";ENOENT")
    );
    assert!(
        request(&mut state, "t=r:x=2:y=1", b"")
            .unwrap()
            .contains(";EINVAL")
    );
    assert!(request(&mut state, "t=r:x=1", b"").is_none());
    assert!(request(&mut state, "t=r:x=1:y=2", b"").is_none());
    assert!(request(&mut state, "t=r:Y=7:x=3", b"").is_none());
    assert!(request(&mut state, "t=r:Y=7", b"").is_none());
    let events: Vec<_> = state
        .take_events()
        .into_iter()
        .map(|(_, event)| format!("{event:?}"))
        .collect();
    assert_eq!(
        events,
        [
            format!("Read {{ generation: {generation}, key: DndKey {{ x: 1, y: 0, handle: 0 }} }}"),
            format!("Read {{ generation: {generation}, key: DndKey {{ x: 1, y: 2, handle: 0 }} }}"),
            format!("Read {{ generation: {generation}, key: DndKey {{ x: 3, y: 0, handle: 7 }} }}"),
            format!("CloseDirectory {{ generation: {generation}, handle: 7 }}"),
        ]
    );

    let uris: String = (0..300)
        .map(|i| format!("file:///drop/{i}%20x\r\n"))
        .collect();
    let (_, response) = input(
        &mut state,
        0,
        DndInput::ReadData {
            generation,
            key: DndKey {
                x: 1,
                y: 0,
                handle: 0,
            },
            kind: 0,
            link: None,
            data: DndBytes(uris.clone().into_bytes()),
            end: true,
        },
    );
    let records = records(&response);
    let (terminator, records) = records.split_last().unwrap();
    // The client is on another machine: the URI list carries X=1.
    assert_eq!(*terminator, "\x1b]72;t=r:x=1:y=0:Y=0:X=1:m=0:i=4;");
    assert!(records.len() > 1);
    let mut decoded = Vec::new();
    for record in records {
        let payload = record
            .strip_prefix("\x1b]72;t=r:x=1:y=0:Y=0:X=1:m=1:i=4;")
            .unwrap();
        assert!(payload.len() <= codec::MAX_PAYLOAD);
        decoded.extend(STANDARD.decode(payload).unwrap());
    }
    assert_eq!(decoded, uris.into_bytes());

    let (_, link) = input(
        &mut state,
        0,
        DndInput::ReadData {
            generation,
            key: DndKey {
                x: 1,
                y: 2,
                handle: 0,
            },
            kind: 1,
            link: Some(2),
            data: DndBytes(b"../target".to_vec()),
            end: true,
        },
    );
    assert!(link.starts_with("\x1b]72;t=r:x=1:y=2:Y=0:X=1:T=2:m=1:i=4;Li4vdGFyZ2V0\x1b\\"));
    // Responses from an older drop are discarded.
    let stale = DndInput::ReadError {
        generation: generation - 1,
        key: DndKey {
            x: 1,
            y: 0,
            handle: 0,
        },
        error: "EIO".into(),
    };
    assert!(input(&mut state, 0, stale).1.is_empty());

    request(&mut state, "t=r:o=2:i=4", b"");
    assert_eq!(
        format!("{:?}", state.take_events()),
        format!("[(0, DropFinished {{ generation: {generation}, operation: 2 }})]")
    );
    let late = DndInput::ReadData {
        generation,
        key: DndKey {
            x: 1,
            y: 0,
            handle: 0,
        },
        kind: 0,
        link: None,
        data: DndBytes(b"late".to_vec()),
        end: true,
    };
    assert!(input(&mut state, 0, late).1.is_empty());
    assert!(
        request(&mut state, "t=r:x=1:i=4", b"")
            .unwrap()
            .contains(";EPERM")
    );
}

#[test]
fn a_failed_payload_read_terminates_the_drop() {
    let mut state = KittyDrop::default();
    let generation = dropped(&mut state, Some("1:remote"));
    assert!(request(&mut state, "t=r:x=1", b"").is_none());
    state.take_events();
    let (_, error) = input(
        &mut state,
        0,
        DndInput::ReadError {
            generation,
            key: DndKey {
                x: 1,
                y: 0,
                handle: 0,
            },
            error: "ENOENT:gone".into(),
        },
    );
    assert_eq!(error, "\x1b]72;t=R:x=1:y=0:Y=0:i=4;ENOENT:gone\x1b\\");
    assert!(matches!(
        state.take_events().as_slice(),
        [(0, DndEvent::DropFinished { generation: current, operation: 0 })] if *current == generation
    ));
    assert!(
        request(&mut state, "t=r:x=1", b"")
            .unwrap()
            .contains(";EPERM")
    );
}

#[test]
fn local_client_lists_are_not_marked_remote_and_request_floods_end_the_drop() {
    let mut state = KittyDrop::default();
    let generation = dropped(&mut state, Some(LOCAL));
    request(&mut state, "t=r:x=1", b"");
    let (_, response) = input(
        &mut state,
        0,
        DndInput::ReadData {
            generation,
            key: DndKey {
                x: 1,
                y: 0,
                handle: 0,
            },
            kind: 0,
            link: None,
            data: DndBytes(b"file:///a\r\n".to_vec()),
            end: true,
        },
    );
    assert!(response.contains("t=r:x=1:y=0:Y=0:X=0:m=0"));
    for _ in 0..MAX_OUTSTANDING {
        assert!(request(&mut state, "t=r:x=2", b"").is_none());
    }
    assert!(
        request(&mut state, "t=r:x=2", b"")
            .unwrap()
            .contains(";EMFILE")
    );
    let events = state.take_events();
    assert!(matches!(
        events.last(),
        Some((0, DndEvent::DropFinished { operation: 0, .. }))
    ));
    assert!(
        request(&mut state, "t=r:x=2", b"")
            .unwrap()
            .contains(";EPERM")
    );
}

#[test]
fn cancellation_reset_and_ownership_release_drop_state() {
    let mut screen = Screen::new(Size::new(80, 24).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b]72;t=a\x1b\\");
    let start = |screen: &mut Screen, controls: &mut ControlStrings| {
        screen.kitty_drop.input(1, hover(&[URI_LIST], 1));
        controls.advance(screen, b"\x1b]72;t=m:o=1\x1b\\");
        assert_eq!(
            screen.kitty_drop.input(1, drop_input(&[URI_LIST], 1)).0,
            KittyDropStatus::Copy
        );
        screen.kitty_drop.take_events();
    };
    start(&mut screen, &mut controls);
    controls.advance(&mut screen, b"\x1b]72;t=r:x=1\x1b\\\x1b]72;t=r:o=0\x1b\\");
    assert!(screen.take_replies().is_empty());
    let events = screen.kitty_drop.take_events();
    assert!(matches!(
        events.as_slice(),
        [
            (1, DndEvent::Read { .. }),
            (1, DndEvent::DropFinished { operation: 0, .. })
        ]
    ));

    // RIS ends the drop and discards queued replies, keeping the registration.
    start(&mut screen, &mut controls);
    controls.advance(&mut screen, b"\x1b]72;t=r:x=1:y=-1\x1b\\\x1bc");
    assert!(screen.take_replies().is_empty());
    assert!(matches!(
        screen.kitty_drop.take_events().as_slice(),
        [(1, DndEvent::DropFinished { operation: 0, .. })]
    ));
    assert_eq!(
        screen.kitty_drop.input(1, hover(&[URI_LIST], 1)).0,
        KittyDropStatus::Reject
    );

    // Another attachment cannot take over the hover, and detaching releases it.
    assert_eq!(
        screen.kitty_drop.input(2, hover(&[URI_LIST], 1)),
        (KittyDropStatus::Reject, Vec::new())
    );
    assert!(screen.kitty_drop.input(2, DndInput::Leave).1.is_empty());
    assert_eq!(
        screen.kitty_drop.detach(1),
        [b"\x1b]72;t=m:x=-1:y=-1;\x1b\\".to_vec()]
    );
    assert_eq!(
        screen.kitty_drop.input(2, hover(&[URI_LIST], 1)).0,
        KittyDropStatus::Reject
    );
    // A dropped transfer of a detached owner ignores late data.
    controls.advance(&mut screen, b"\x1b]72;t=m:o=1\x1b\\");
    screen.kitty_drop.input(2, drop_input(&[URI_LIST], 1));
    let generation = screen.kitty_drop.generation;
    screen.kitty_drop.detach(2);
    let late = DndInput::ReadError {
        generation,
        key: DndKey {
            x: 1,
            y: 0,
            handle: 0,
        },
        error: "EIO".into(),
    };
    assert!(screen.kitty_drop.input(2, late).1.is_empty());
    controls.advance(&mut screen, b"\x1b]72;t=r:x=1\x1b\\");
    assert_eq!(
        screen.take_replies(),
        [b"\x1b]72;t=R:x=1;EPERM\x1b\\".to_vec()]
    );
}

fn offered(state: &mut KittyDrop) -> u64 {
    request(state, "t=o:x=1:i=9", b"1:remote");
    let (status, offer) = input(
        state,
        1,
        DndInput::Gesture {
            gesture: 4,
            position: POINT,
        },
    );
    assert_eq!(status, KittyDropStatus::Copy);
    assert_eq!(offer, "\x1b]72;t=o:x=2:y=3:X=19:Y=38:i=9;\x1b\\");
    assert!(request(state, "t=o:o=3:i=9", b"text/uri-list text/plain").is_none());
    // Yazi's chunked pre-sent data: later chunks carry only `m`.
    let uri = STANDARD.encode("file:///home/u/a.txt");
    let (first, rest) = uri.split_at(8);
    assert!(request(state, "t=p:x=0:m=1", first.as_bytes()).is_none());
    assert!(request(state, "m=0", rest.as_bytes()).is_none());
    assert!(request(state, "t=p:x=0", b"").is_none());
    // A text icon is accepted and not shown.
    assert!(
        request(
            state,
            "t=p:x=-1:y=0:X=6:Y=4:o=0",
            STANDARD.encode("1 file").as_bytes()
        )
        .is_none()
    );
    assert!(request(state, "t=P:x=-1", b"").is_none());
    let events = state.take_events();
    let [
        (
            1,
            DndEvent::DragStart {
                generation,
                gesture: 4,
                operations: 3,
                mimes,
                presented,
                machine,
            },
        ),
    ] = events.as_slice()
    else {
        panic!("{events:?}");
    };
    assert_eq!(mimes, &["text/uri-list", "text/plain"]);
    assert_eq!(presented[0].as_ref().unwrap().0, b"file:///home/u/a.txt");
    assert!(presented[1].is_none());
    assert_eq!(machine.as_deref(), Some("1:remote"));
    *generation
}

#[test]
fn drag_out_offers_starts_and_streams_client_data_to_the_gui() {
    let mut state = KittyDrop::default();
    let generation = offered(&mut state);
    // Data before the drag starts is a protocol error only after OK.
    assert_eq!(
        input(
            &mut state,
            2,
            DndInput::Started {
                generation,
                error: None
            }
        )
        .1,
        ""
    );
    assert_eq!(
        input(
            &mut state,
            1,
            DndInput::Started {
                generation,
                error: None
            }
        )
        .1,
        "\x1b]72;t=E:i=9;OK\x1b\\"
    );
    for (request, expected) in [
        (
            DndInput::Accepted {
                generation,
                mime: 0,
            },
            "t=e:x=1:y=0:i=9;",
        ),
        (
            DndInput::Action {
                generation,
                operation: 2,
            },
            "t=e:x=2:o=2:i=9;",
        ),
        (DndInput::Dropped { generation }, "t=e:x=3:i=9;"),
        (
            DndInput::RequestMime {
                generation,
                index: 1,
            },
            "t=e:x=5:y=1:i=9;",
        ),
        (
            DndInput::RequestFile {
                generation,
                index: 1,
            },
            "t=k:x=1:i=9;",
        ),
    ] {
        assert_eq!(
            input(&mut state, 1, request).1,
            format!("\x1b]72;{expected}\x1b\\")
        );
    }
    let body = vec![7u8; 5000];
    let encoded = STANDARD.encode(&body);
    let (first, second) = encoded.split_at(4096);
    request(&mut state, "t=k:x=1:y=0:Y=0:X=0:m=1:i=9", first.as_bytes());
    request(&mut state, "t=k:x=1:y=0:Y=0:X=0:m=1:i=9", second.as_bytes());
    request(&mut state, "t=k:x=1:y=0:Y=0:X=0:m=0:i=9", b"");
    request(
        &mut state,
        "t=e:y=1:m=1",
        STANDARD.encode("hello").as_bytes(),
    );
    request(&mut state, "t=e:y=1:m=0", b"");
    request(&mut state, "t=E:y=0", b"ENOENT:no such data");
    let mut file = Vec::new();
    let mut ended = false;
    let mut text = Vec::new();
    for (owner, event) in state.take_events() {
        assert_eq!(owner, 1);
        match event {
            DndEvent::DragFile {
                key,
                kind: 0,
                data,
                end,
                ..
            } => {
                assert_eq!(
                    key,
                    DndKey {
                        x: 1,
                        y: 0,
                        handle: 0
                    }
                );
                file.extend(data.0);
                ended |= end;
            }
            DndEvent::DragData { index: 1, data, .. } => text.extend(data.0),
            DndEvent::DragError {
                index: Some(0),
                error,
                ..
            } => assert_eq!(error, "ENOENT:no such data"),
            event => panic!("{event:?}"),
        }
    }
    assert!(ended);
    assert_eq!(file, body);
    assert_eq!(text, b"hello");
    // Move is reported only from the target's confirmation.
    assert_eq!(
        input(
            &mut state,
            1,
            DndInput::Finished {
                generation,
                cancelled: false,
                operation: Some(2),
            }
        )
        .1,
        "\x1b]72;t=e:x=4:y=0:o=2:i=9;\x1b\\"
    );
    assert!(
        input(&mut state, 1, DndInput::Dropped { generation })
            .1
            .is_empty()
    );
}

#[test]
fn drag_out_cancellation_errors_and_detach_end_the_drag() {
    let mut state = KittyDrop::default();
    let generation = offered(&mut state);
    // Sending drag data before `t=E;OK` aborts with EINVAL.
    assert_eq!(
        request(&mut state, "t=e:y=0:m=0", b"").unwrap(),
        "\x1b]72;t=E:i=9;EINVAL\x1b\\"
    );
    assert!(matches!(
        state.take_events().as_slice(),
        [(1, DndEvent::DragCancelled { generation: g })] if *g == generation
    ));
    assert!(
        input(
            &mut state,
            1,
            DndInput::Started {
                generation,
                error: None
            }
        )
        .1
        .is_empty()
    );

    // The client cancels a running drag; the GUI reports the cancelled finish.
    let generation = offered(&mut state);
    input(
        &mut state,
        1,
        DndInput::Started {
            generation,
            error: None,
        },
    );
    request(&mut state, "t=E:y=-1", b"");
    assert!(matches!(
        state.take_events().as_slice(),
        [(1, DndEvent::DragCancelled { .. })]
    ));
    assert_eq!(
        input(
            &mut state,
            1,
            DndInput::Finished {
                generation,
                cancelled: true,
                operation: Some(2)
            }
        )
        .1,
        "\x1b]72;t=e:x=4:y=1:i=9;\x1b\\"
    );

    // A released gesture is refused; a disconnected owner cancels the drag.
    let generation = offered(&mut state);
    assert_eq!(
        input(
            &mut state,
            1,
            DndInput::Started {
                generation,
                error: Some("EPERM".into())
            }
        )
        .1,
        "\x1b]72;t=E:i=9;EPERM\x1b\\"
    );
    let generation = offered(&mut state);
    input(
        &mut state,
        1,
        DndInput::Started {
            generation,
            error: None,
        },
    );
    assert_eq!(
        state.detach(1),
        [b"\x1b]72;t=e:x=4:y=1:i=9;\x1b\\".to_vec()]
    );
    // Without a gesture, an agreement is not accepted.
    assert_eq!(
        request(&mut state, "t=o:o=1:i=9", b"text/plain").unwrap(),
        "\x1b]72;t=E:i=9;EPERM\x1b\\"
    );
    request(&mut state, "t=o:x=2:i=9", b"");
    assert_eq!(
        input(
            &mut state,
            1,
            DndInput::Gesture {
                gesture: 4,
                position: POINT
            }
        )
        .0,
        KittyDropStatus::Disabled
    );
}

#[test]
fn osc72_records_survive_every_pty_split_including_semicolons() {
    let stream = [
        b"\x1b]72;t=o:x=1;1:m\x1b\\".as_slice(),
        b"\x1b]72;t=o:o=1;text/plain\x1b\\",
        b"\x1b]72;t=p:x=0:m=1;aGVs\x1b\\\x1b]72;m=0;bG8\x1b\\\x1b]72;t=p:x=0\x1b\\",
        b"\x1b]72;t=P:x=-1\x1b\\",
    ]
    .concat();
    let registered = stream.iter().position(|b| *b == b'\\').unwrap() + 1;
    let (registration, rest) = stream.split_at(registered);
    for split in 0..=rest.len() {
        let mut screen = Screen::new(Size::new(20, 4).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, registration);
        let gesture = DndInput::Gesture {
            gesture: 4,
            position: POINT,
        };
        assert_eq!(screen.kitty_drop.input(1, gesture).0, KittyDropStatus::Copy);
        controls.advance(&mut screen, &rest[..split]);
        controls.advance(&mut screen, &rest[split..]);
        let events = screen.kitty_drop.take_events();
        let [
            (
                1,
                DndEvent::DragStart {
                    generation,
                    presented,
                    ..
                },
            ),
        ] = events.as_slice()
        else {
            panic!("split {split}: {events:?}");
        };
        assert_eq!(presented[0].as_ref().unwrap().0, b"hello", "split {split}");
        screen.kitty_drop.input(
            1,
            DndInput::Started {
                generation: *generation,
                error: None,
            },
        );
        controls.advance(&mut screen, b"\x1b]72;t=E:y=0;EIO:read;failed\x1b\\");
        assert!(matches!(
            screen.kitty_drop.take_events().as_slice(),
            [(1, DndEvent::DragError { index: Some(0), error, .. })] if error == "EIO:read;failed"
        ));
    }
}

#[test]
fn wire_bytes_round_trip_as_base64_text() {
    let event = DndEvent::DragData {
        generation: 3,
        index: 0,
        data: DndBytes(vec![0, 255, 7]),
        end: true,
    };
    let text = serde_json::to_string(&event).unwrap();
    assert!(text.contains("\"AP8H\""), "{text}");
    let DndEvent::DragData { data, .. } = serde_json::from_str(&text).unwrap() else {
        panic!()
    };
    assert_eq!(data.0, [0, 255, 7]);
}

mod codec_properties;
mod source_sequences;
mod target_sequences;

fn cases(default: u32) -> proptest::test_runner::Config {
    let mut config = proptest::test_runner::Config::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = default;
    }
    config
}
