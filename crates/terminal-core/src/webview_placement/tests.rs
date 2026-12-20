mod extended;

use super::stream_observation::{COLS, Observation, capture};
use super::*;
use proptest::prelude::*;
use std::collections::BTreeSet;

const PREFIX: &str = "前e\u{301}\x1b[3;5H";
const SUFFIX: &str = "\x1b[4;1H後e\u{301}end\x1b[6n";
const PLACE: &str = "Oa=T,i=1,p=1,c=2,r=1,C=1;YQ==";
const OTHER: &str = "Oa=T,i=2,p=2,c=3,r=2,C=1;Yg==";
const REMOVE: &str = "Oa=d,d=i,i=1,p=1";
const DELETE_VISIBLE: &str = "Oa=d,d=a";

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

fn text_only() -> Observation {
    let observed = capture(format!("{PREFIX}{SUFFIX}").as_bytes(), []);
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
    fn placement_and_deletion_are_independent_of_pty_read_boundaries(
        offsets in proptest::collection::btree_set(0..128usize, 2..12),
    ) {
        let text_only = text_only();
        for (payload, remaining, reply) in [
            ("Oa=p,i=1,p=1,c=4,r=3,C=1", 2, Some(b"\x1b_Oi=1,p=1;OK\x1b\\".as_slice())),
            (REMOVE, 1, Some(b"\x1b_Oi=1,p=1;OK\x1b\\")),
            (DELETE_VISIBLE, 0, None),
            ("Oa=d,d=i,i=3,p=1", 2, Some(b"\x1b_Oi=3,p=1;ENOENT\x1b\\")),
        ] {
            let output = format!("{PREFIX}\x1b_{PLACE}\x1b\\\x1b_{OTHER}\x1b\\\x1b_{payload}\x1b\\{SUFFIX}");
            let bytes = output.as_bytes();
            let whole = capture(bytes, []);
            prop_assert_eq!(&whole.cells, &text_only.cells, "APC {:?}", payload);
            prop_assert_eq!(whole.placements.len(), remaining, "APC {:?}", payload);
            if payload == REMOVE {
                prop_assert_eq!((whole.placements[0].cols, whole.placements[0].rows), (3,2));
            }
            if payload.starts_with("Oa=p") {
                prop_assert_eq!((whole.placements[1].cols, whole.placements[1].rows), (4,3));
            }
            let mut replies = vec![b"\x1b_Oi=1,p=1;OK\x1b\\".as_slice(), b"\x1b_Oi=2,p=2;OK\x1b\\"];
            replies.extend(reply);
            replies.push(b"\x1b[4;7R");
            prop_assert_eq!(&whole.replies, &replies, "APC {:?}", payload);
            let terminator_slash = bytes.len() - SUFFIX.len() - 1;
            let cuts: BTreeSet<_> = offsets
                .iter()
                .map(|at| at % (bytes.len() - 1) + 1)
                .chain([1, terminator_slash])
                .collect();
            prop_assert_eq!(capture(bytes, cuts.iter().copied()), whole, "APC {:?}, splits {:?}", payload, cuts);
        }
    }
}

#[test]
fn adjacent_and_incomplete_placements_across_terminators_and_utf8() {
    // The third APC is aborted by CSI and the final APC ends before the backslash.
    let output =
        format!("{PREFIX}\x1b_{PLACE}\x1b\\\x1b_{OTHER}\x1b\\\x1b_{PLACE}{SUFFIX}\x1b_{PLACE}\x1b");
    let cuts: BTreeSet<_> = output
        .as_bytes()
        .windows(2)
        .enumerate()
        .filter_map(|(offset, pair)| (pair == b"\x1b\\").then_some(offset + 1))
        .chain([1, output.len() - 1])
        .collect();
    let observed = capture(output.as_bytes(), []);
    assert_eq!(observed.cells, text_only().cells);
    assert_eq!(
        observed
            .placements
            .iter()
            .map(|view| (view.col, view.row, view.cols, view.rows))
            .collect::<Vec<_>>(),
        [(4, 2, 2, 1), (4, 2, 3, 2)]
    );
    assert_eq!(
        observed.replies,
        [
            b"\x1b_Oi=1,p=1;OK\x1b\\".as_slice(),
            b"\x1b_Oi=2,p=2;OK\x1b\\",
            b"\x1b[4;7R"
        ]
    );
    assert_eq!(capture(output.as_bytes(), cuts), observed);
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
