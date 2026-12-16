use super::*;
use KittyDropStatus::{Copy, Move, Reject};
use proptest::prelude::*;

const KEY: DndKey = DndKey {
    x: 1,
    y: 0,
    handle: 0,
};
const MIME: &str = "text/plain";

#[derive(Clone, Copy, Debug)]
enum Step {
    Hover(u64),
    Answer(bool),
    Release(u64),
    Detach(u64),
    Cancel,
    Register,
}

fn data(generation: u64) -> DndInput {
    DndInput::ReadData {
        generation,
        key: KEY,
        kind: 0,
        link: None,
        data: DndBytes(b"ok".to_vec()),
        end: true,
    }
}

// Observe the GUI and PTY, not internal state. Probe a stale generation and the
// wrong attachment while a real read is outstanding, before delivering its reply.
fn probe(state: &mut KittyDrop, client: u32, active: Option<u64>, generation: u64) {
    let read = |id| format!("t=r:x=1:i={id}");
    let denied = |id| Some(format!("\x1b]72;t=R:x=1:i={id};EPERM\x1b\\"));
    let other = if client == 4 { 5 } else { 4 };
    assert_eq!(request(state, &read(other), b""), denied(other));
    assert!(state.take_events().is_empty());

    let response = request(state, &read(client), b"");
    let events = state.take_events();
    if let Some(owner) = active {
        assert!(generation > 0);
        assert_eq!(response, None);
        assert!(
            matches!(
                events.as_slice(),
                [(recipient, DndEvent::Read { generation: g, key: KEY })]
                    if *recipient == owner && *g == generation
            ),
            "{events:?}"
        );
        assert!(input(state, owner, data(generation - 1)).1.is_empty());
        assert!(input(state, 3 - owner, data(generation)).1.is_empty());
        let header = "\x1b]72;t=r:x=1:y=0:Y=0:X=0";
        let expected = format!("{header}:m=1:i={client};b2s=\x1b\\{header}:m=0:i={client};\x1b\\");
        assert_eq!(input(state, owner, data(generation)).1, expected);
    } else {
        assert_eq!(response, denied(client));
        assert!(events.is_empty(), "{events:?}");
        for owner in [1, 2] {
            assert!(input(state, owner, data(generation)).1.is_empty());
        }
    }
    assert!(state.take_events().is_empty());
}

fn release(
    state: &mut KittyDrop,
    owner: u64,
    event: DndInput,
    expected: KittyDropStatus,
) -> Option<u64> {
    let (actual, reply) = input(state, owner, event);
    assert_eq!(actual, expected);
    let events = state.take_events();
    match events.as_slice() {
        [
            (
                who,
                DndEvent::DropStarted {
                    transfer: 2,
                    generation,
                },
            ),
        ] if expected != Reject => {
            assert_eq!(*who, owner);
            assert!(reply.starts_with("\x1b]72;t=M:"));
            Some(*generation)
        }
        [(who, DndEvent::DropRejected { transfer: 2 })] if expected == Reject => {
            assert_eq!(*who, owner);
            assert!(!reply.contains("t=M:"));
            None
        }
        _ => panic!("wrong release events for {expected:?}: {events:?}"),
    }
}

fn check_steps(steps: &[Step]) {
    let mut state = KittyDrop::default();
    let mut client = 4;
    assert_eq!(request(&mut state, "t=a:i=4", b""), None);
    // A GUI may hold a hover, the client's approval, or a completed drop.
    // Starting the next hover invalidates the previous drop.
    let mut pending = None;
    let mut approved = None;
    let mut active = None;
    let mut generation = 0;
    for &step in steps {
        match step {
            Step::Hover(owner) => {
                if pending.is_none() {
                    pending = Some(owner);
                    active = None;
                }
                let status = if approved == Some(owner) {
                    Copy
                } else {
                    Reject
                };
                assert_eq!(input(&mut state, owner, hover(&[MIME], 1)).0, status);
            }
            Step::Answer(yes) => {
                let header = format!("t=m:o={}:i={client}", u8::from(yes));
                assert_eq!(request(&mut state, &header, MIME.as_bytes()), None);
                approved = pending.filter(|_| yes);
            }
            Step::Release(owner) => {
                let status = if approved == Some(owner) {
                    Copy
                } else {
                    Reject
                };
                if let Some(next) = release(&mut state, owner, drop_input(&[MIME], 1), status) {
                    assert!(next > generation);
                    generation = next;
                    active = Some(owner);
                }
                if pending == Some(owner) {
                    pending = None;
                    approved = None;
                }
            }
            Step::Detach(owner) => {
                state.detach(owner);
                pending = pending.filter(|who| *who != owner);
                approved = approved.filter(|who| *who != owner);
                active = active.filter(|who| *who != owner);
            }
            Step::Cancel | Step::Register => {
                if matches!(step, Step::Register) {
                    client = if client == 4 { 5 } else { 4 };
                    assert_eq!(request(&mut state, &format!("t=a:i={client}"), b""), None);
                } else if active.is_some() {
                    assert_eq!(request(&mut state, "t=r:o=0", b""), None);
                } else {
                    state.reset_transfer();
                }
                pending = None;
                approved = None;
                active = None;
            }
        }
        assert!(state.take_events().iter().all(|(_, event)| matches!(
            event,
            DndEvent::DropStatus { .. } | DndEvent::DropFinished { operation: 0, .. }
        )));
        probe(&mut state, client, active, generation);
    }
}

#[test]
fn release_rechecks_mime_and_operation_without_another_hover() {
    for answer in [1, 2] {
        for offered in [1, 2, 3] {
            for mime in [MIME, "image/png"] {
                let mut state = KittyDrop::default();
                assert_eq!(request(&mut state, "t=a:i=4", b""), None);
                assert_eq!(input(&mut state, 1, hover(&[MIME], 3)).0, Reject);
                let header = format!("t=m:o={answer}:i=4");
                assert_eq!(request(&mut state, &header, MIME.as_bytes()), None);
                let approved = if answer == 1 { Copy } else { Move };
                assert!(matches!(state.take_events().as_slice(), [
                    (1, DndEvent::DropStatus { hover: 1, status: Reject }),
                    (1, DndEvent::DropStatus { hover: 1, status })
                ] if *status == approved));
                let expected = match (mime, answer, offered) {
                    (MIME, 1, 1 | 3) => Copy,
                    (MIME, 2, 2 | 3) => Move,
                    _ => Reject,
                };
                let grant = release(&mut state, 1, drop_input(&[mime], offered), expected);
                probe(&mut state, 4, grant.map(|_| 1), grant.unwrap_or_default());
            }
        }
    }
}

#[test]
fn a_new_drop_requires_fresh_approval_even_if_the_gui_or_client_is_reused() {
    use Step::*;
    check_steps(&[
        Hover(1),
        Answer(true),
        Release(2),
        Release(1),
        Detach(2),
        Cancel,
        Hover(1),
        Release(1),
        Hover(1),
        Answer(true),
        Release(1),
        Hover(2),
        Answer(true),
        Release(2),
        Detach(2),
        Hover(1),
        Answer(true),
        Register,
        Release(1),
        Hover(2),
        Answer(true),
        Release(2),
        Register,
        Release(2),
    ]);
}

proptest! {
    #![proptest_config(cases(32))]

    #[test]
    fn each_read_requires_an_approved_drop_in_the_current_session(
        steps in prop::collection::vec(prop_oneof![
            3 => (1u64..=2).prop_map(Step::Hover),
            3 => Just(Step::Answer(true)),
            1 => Just(Step::Answer(false)),
            3 => (1u64..=2).prop_map(Step::Release),
            1 => (1u64..=2).prop_map(Step::Detach),
            1 => Just(Step::Cancel),
            1 => Just(Step::Register),
        ], 1..=32),
    ) {
        check_steps(&steps);
    }
}
