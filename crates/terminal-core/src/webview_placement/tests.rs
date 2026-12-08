use super::*;
use crate::{Screen, Size, control_strings::ControlStrings};
use proptest::prelude::*;
use std::collections::BTreeSet;

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";
const COLS: u16 = 12;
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Observation {
    cells: Vec<String>,
    cursor: Option<(u16, u16)>,
    placements: Vec<WebviewPlacement>,
    changes: Vec<WebviewChange>,
    replies: Vec<Vec<u8>>,
}

fn placement(id: &str, col: u16, row: i32, cols: u16, rows: u16) -> WebviewPlacement {
    WebviewPlacement {
        id: id.to_owned(),
        col,
        row,
        cols,
        rows,
    }
}

fn observe(output: &[u8], cuts: impl IntoIterator<Item = usize>) -> Observation {
    let mut screen = Screen::new(Size::new(COLS, 6).unwrap()).unwrap();
    // An existing placement makes each type of unmount observable.
    for (instance, col) in [(INSTANCE, 0), (OTHER, 2)] {
        let id = InlineTicket::parse(instance.as_bytes()).unwrap();
        assert!(screen.ghostty.register(id));
        screen
            .ghostty
            .mount(id, col, 0, Extent::new(2, 1).unwrap())
            .unwrap();
    }
    screen.ghostty.take_changes();

    let mut controls = ControlStrings::default();
    let mut start = 0;
    for end in cuts.into_iter().chain([output.len()]) {
        controls.advance(&mut screen, &output[start..end]);
        start = end;
    }
    let frame = screen.frame();
    Observation {
        cells: frame.cells.into_iter().map(|cell| cell.text).collect(),
        cursor: frame.input_position,
        placements: frame.webviews,
        changes: screen.ghostty.take_changes(),
        replies: screen.take_replies(),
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
            let cuts: BTreeSet<_> = offsets.iter().map(|at| at % (bytes.len() - 1) + 1).collect();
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
