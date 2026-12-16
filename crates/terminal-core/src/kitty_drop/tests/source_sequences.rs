use super::*;
use proptest::prelude::*;

#[derive(Clone, Copy, Debug)]
enum Stop {
    Cancel,
    Detach,
    Replace,
    Reset,
}

const STOPS: [Stop; 4] = [Stop::Cancel, Stop::Detach, Stop::Replace, Stop::Reset];

fn start(state: &mut KittyDrop, owner: u64, id: u32) -> u64 {
    let gesture = DndInput::Gesture {
        gesture: 5,
        position: POINT,
    };
    assert_eq!(input(state, owner, gesture).0, KittyDropStatus::Copy);
    assert_eq!(
        request(state, &format!("t=o:o=1:i={id}"), b"text/plain"),
        None
    );
    assert_eq!(request(state, &format!("t=P:x=-1:i={id}"), b""), None);
    let events = state.take_events();
    let [
        (
            receiver,
            DndEvent::DragStart {
                generation,
                presented,
                ..
            },
        ),
    ] = events.as_slice()
    else {
        panic!("expected only DragStart: {events:?}");
    };
    assert_eq!(*receiver, owner);
    assert_eq!(presented, &[None]);
    let generation = *generation;
    let started = DndInput::Started {
        generation,
        error: None,
    };
    assert_eq!(
        input(state, owner, started).1,
        format!("\x1b]72;t=E:i={id};OK\x1b\\")
    );
    let read = DndInput::RequestMime {
        generation,
        index: 0,
    };
    assert_eq!(
        input(state, owner, read).1,
        format!("\x1b]72;t=e:x=5:y=0:i={id};\x1b\\")
    );
    generation
}

fn interrupt(state: &mut KittyDrop, generation: u64, stop: Stop) {
    // "old" is delivered, but a fifth base64 character is still buffered.
    assert_eq!(request(state, "t=e:y=0:m=1:i=9", b"b2xkY"), None);
    assert!(matches!(
        state.take_events().as_slice(),
        [(1, DndEvent::DragData { generation: g, index: 0, data, end: false })]
            if *g == generation && data.0 == b"old"
    ));
    match stop {
        Stop::Cancel => {
            assert_eq!(request(state, "t=E:y=-1:i=9", b""), None);
            let done = DndInput::Finished {
                generation,
                cancelled: true,
                operation: None,
            };
            assert_eq!(input(state, 1, done).1, "\x1b]72;t=e:x=4:y=1:i=9;\x1b\\");
        }
        Stop::Detach => {
            assert_eq!(
                state.detach(1),
                [b"\x1b]72;t=e:x=4:y=1:i=9;\x1b\\".to_vec()]
            );
            assert!(state.take_events().is_empty());
            return;
        }
        Stop::Replace => assert_eq!(request(state, "t=o:x=1:i=10", b""), None),
        Stop::Reset => state.reset_transfer(),
    }
    assert!(matches!(
        state.take_events().as_slice(),
        [(1, DndEvent::DragCancelled { generation: g })] if *g == generation
    ));
}

fn restart(stop: Stop, body: &[u8], offset: usize, padded: bool) {
    let mut state = KittyDrop::default();
    assert_eq!(request(&mut state, "t=o:x=1:i=9", b""), None);
    let old = start(&mut state, 1, 9);
    interrupt(&mut state, old, stop);

    // Use the same MIME index and no pre-sent data so the key cannot mask stale decoder state.
    let id = if matches!(stop, Stop::Replace) { 10 } else { 9 };
    let generation = start(&mut state, 2, id);
    assert_ne!(generation, old);
    let stale = DndInput::Finished {
        generation: old,
        cancelled: false,
        operation: Some(1),
    };
    assert!(input(&mut state, 2, stale).1.is_empty());
    let foreign = if id == 9 { 10 } else { 9 };
    assert_eq!(
        request(&mut state, &format!("t=e:y=0:i={foreign}"), b"b2xk"),
        None
    );
    assert!(state.take_events().is_empty());

    let encoded = STANDARD.encode(body);
    let bare = encoded.trim_end_matches('=');
    let payload = if padded { &encoded } else { bare };
    let (first, rest) = payload.split_at(1 + offset % (bare.len() - 1));
    let header = format!("t=e:y=0:i={id}:m=1");
    assert_eq!(request(&mut state, &header, first.as_bytes()), None);
    assert_eq!(
        request(&mut state, "t=q:i=7", b"").as_deref(),
        Some("\x1b]72;t=q:i=7;\x1b\\")
    );
    assert_eq!(request(&mut state, "m=1", rest.as_bytes()), None);
    assert_eq!(request(&mut state, "m=0", b""), None);

    let mut decoded = Vec::new();
    let mut finished = false;
    for (owner, event) in state.take_events() {
        let DndEvent::DragData {
            generation: current,
            index: 0,
            data,
            end,
        } = event
        else {
            panic!("unexpected drag event: {event:?}");
        };
        assert_eq!((owner, current), (2, generation));
        assert!(!finished, "data after the terminal record");
        decoded.extend(data.0);
        finished = end;
    }
    assert!(finished);
    assert_eq!(decoded, body);
}

#[test]
fn interrupted_drags_do_not_carry_partial_base64_into_a_new_drag() {
    for stop in STOPS {
        for body in [b"a".as_slice(), b"ab", b"abc"] {
            for padded in [false, true] {
                restart(stop, body, 0, padded);
            }
        }
    }
}

proptest! {
    #![proptest_config(cases(32))]

    #[test]
    fn restarted_drag_only_delivers_the_new_owners_stream(
        stop in prop::sample::select(STOPS.to_vec()),
        body in prop::collection::vec(any::<u8>(), 1..=3072),
        offset in 0..4096usize,
        padded in any::<bool>()
    ) {
        restart(stop, &body, offset, padded);
    }
}
