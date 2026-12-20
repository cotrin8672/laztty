mod extended;

use super::stream_observation::{COLS, INSTANCE, OTHER, Observation, observe};
use super::*;
use proptest::prelude::*;
use std::collections::BTreeSet;

const PREFIX: &str = "前e\u{301}\x1b[3;5H";
const SUFFIX: &str = "\x1b[4;1H後e\u{301}end\x1b[6n";

#[derive(serde::Deserialize)]
struct Case {
    payload: String,
    #[serde(flatten)]
    expected: Expected,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "expected", rename_all = "snake_case")]
enum Expected {
    Mount { rows: u16, cols: u16 },
    Unmount,
    UnmountAll,
    Ignore,
}

fn cases() -> Vec<Case> {
    serde_json::from_str(include_str!("../../../../tests/fixtures/orzma-apc.json")).unwrap()
}

#[test]
fn orzma_apc_conformance() {
    for Case { payload, expected } in cases() {
        let actual = match Command::parse(payload.as_bytes()) {
            Some(Command::Mount(id, extent)) => {
                assert_eq!(id.as_str(), INSTANCE, "{payload:?}");
                Expected::Mount {
                    rows: extent.rows,
                    cols: extent.cols,
                }
            }
            Some(Command::Unmount(Some(id))) => {
                assert_eq!(id.as_str(), INSTANCE, "{payload:?}");
                Expected::Unmount
            }
            Some(Command::Unmount(None)) => Expected::UnmountAll,
            None => Expected::Ignore,
        };
        assert_eq!(actual, expected, "{payload:?}");
    }
}

fn placement(id: &str, col: i32, row: i32, cols: u16, rows: u16) -> WebviewPlacement {
    WebviewPlacement {
        id: id.to_owned(),
        col,
        row,
        cols,
        rows,
        ..Default::default()
    }
}

fn mounted(id: &str, cols: u16, rows: u16) -> WebviewChange {
    WebviewChange::Mounted {
        instance: id.to_owned(),
        rows,
        cols,
    }
}

fn text_only() -> Observation {
    let observed = observe(format!("{PREFIX}{SUFFIX}").as_bytes(), []);
    assert_eq!(&observed.cells[..3], ["前", "", "e\u{301}"]);
    let fourth_row = 3 * usize::from(COLS);
    assert_eq!(
        &observed.cells[fourth_row..fourth_row + 6],
        ["後", "", "e\u{301}", "e", "n", "d"],
    );
    assert_eq!(observed.replies, [b"\x1b[4;7R"]);
    observed
}

proptest! {
    #![proptest_config({
        let mut config = ProptestConfig::default();
        if std::env::var_os("PROPTEST_CASES").is_none() {
            config.cases = 32;
        }
        config
    })]

    #[test]
    fn mixed_mounts_removals_and_cursor_moves_survive_pty_splits(
        operations in proptest::collection::vec(any::<u8>(), 4..=32),
    ) {
        apc_fuzz::check_apc_stream(&operations);
    }

    #[test]
    fn fixture_apc_is_independent_of_pty_read_boundaries(
        offsets in proptest::collection::btree_set(0..128usize, 2..12),
    ) {
        let text_only = text_only();
        for Case { payload, expected } in cases() {
            let output = format!("{PREFIX}\x1b_{payload}\x1b\\{SUFFIX}");
            let bytes = output.as_bytes();
            let mut expected_output = text_only.clone();
            match expected {
                Expected::Mount { rows, cols } => {
                    expected_output.placements.remove(0);
                    expected_output.placements.push(placement(INSTANCE, 4, 2, cols, rows));
                    expected_output.changes.push(mounted(INSTANCE, cols, rows));
                }
                Expected::Unmount => {
                    expected_output.placements.remove(0);
                    expected_output.changes.push(WebviewChange::Unmounted {
                        instance: Some(INSTANCE.to_owned()),
                    });
                }
                Expected::UnmountAll => {
                    expected_output.placements.clear();
                    expected_output.changes.push(WebviewChange::Unmounted { instance: None });
                }
                Expected::Ignore => {}
            }
            let whole = observe(bytes, []);
            prop_assert_eq!(&whole, &expected_output, "APC {:?}", payload);
            let terminator_slash = bytes.len() - SUFFIX.len() - 1;
            let cuts: BTreeSet<_> = offsets
                .iter()
                .map(|at| at % (bytes.len() - 1) + 1)
                .chain([1, terminator_slash])
                .collect();
            prop_assert_eq!(observe(bytes, cuts.iter().copied()), whole, "APC {:?}, splits {:?}", payload, cuts);
        }
    }
}

#[test]
fn adjacent_and_incomplete_placements_across_terminators_and_utf8() {
    let mount = format!("\x1b_Omount;n={INSTANCE},r=1,c=2");
    let other_mount = format!("\x1b_Omount;n={OTHER},r=2,c=3");
    // The third APC is aborted by CSI and the final APC ends before the backslash.
    let output = format!("{PREFIX}{mount}\x1b\\{other_mount}\x1b\\{mount}{SUFFIX}{mount}\x1b");
    let cuts: BTreeSet<_> = output
        .as_bytes()
        .windows(2)
        .enumerate()
        .filter_map(|(offset, pair)| (pair == b"\x1b\\").then_some(offset + 1))
        .chain([1, output.len() - 1])
        .collect();
    let mut expected = text_only();
    expected.placements = vec![
        placement(INSTANCE, 4, 2, 2, 1),
        placement(OTHER, 4, 2, 3, 2),
    ];
    expected.changes = vec![mounted(INSTANCE, 2, 1), mounted(OTHER, 3, 2)];
    assert_eq!(observe(output.as_bytes(), []), expected);
    assert_eq!(observe(output.as_bytes(), cuts), expected);
}

// The normal worker consumes arbitrary PTY read chunks and serializes
// protocol replies through the same path as other terminal queries.
#[test]
fn offline_apc_worker_obeys_host_startup_and_deletes_documents() {
    use std::{sync::mpsc, time::Duration};
    let start = |offline_apc| {
        let (pty, input) = crossbeam_channel::unbounded();
        let (output, replies) = mpsc::channel();
        let terminal = TerminalSession::test_session_with_frame_mode(
            move || {
                let mut screen = crate::Screen::new(crate::Size::new(20, 8).unwrap()).unwrap();
                if offline_apc {
                    assert!(screen.ghostty.enable_apc_v2());
                }
                screen
            },
            |_| {},
            input,
            output,
            crate::FrameMode::OnDemand,
        );
        (terminal, pty, replies)
    };
    let wait = Duration::from_secs(3);
    const PUT: &[u8] = b"\x1b_Oa=T,i=9,p=3,r=1,c=2,C=1;PGI+T0s8L2I+\x1b\\";
    let (terminal, pty, replies) = start(false);
    let mut ignored = PUT.to_vec();
    ignored.extend_from_slice(b"\x1b[6n");
    pty.send(ignored).unwrap();
    assert_eq!(replies.recv_timeout(wait).unwrap(), b"\x1b[1;1R");
    assert!(terminal.frame_with_history(false).0.webviews.is_empty());

    let (terminal, pty, replies) = start(true);
    for byte in PUT {
        pty.send(vec![*byte]).unwrap();
    }
    assert_eq!(
        replies.recv_timeout(wait).unwrap(),
        b"\x1b_Oi=9,p=3;OK\x1b\\"
    );
    let id = terminal.frame_with_history(false).0.webviews[0].id.clone();
    assert_eq!(terminal.apc_document(&id).unwrap().text(), "<b>OK</b>");
    pty.send(b"\x1b_Oa=d,d=I,i=9\x1b\\".to_vec()).unwrap();
    assert_eq!(replies.recv_timeout(wait).unwrap(), b"\x1b_Oi=9;OK\x1b\\");
    assert!(terminal.apc_document(&id).is_none());
    assert!(terminal.frame_with_history(false).0.webviews.is_empty());
}
