use super::*;
use proptest::{prelude::*, test_runner::TestCaseResult};

#[derive(Clone, Copy, Debug)]
enum Edit {
    Text(bool, u8, u8, bool),
    Scroll(bool, bool),
    Overscan(bool),
    Resize,
    Tab,
    StaleBase,
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        6 => any::<(bool, u8, u8, bool)>().prop_map(|(pane, row, col, wide)| Edit::Text(pane, row, col, wide)),
        3 => any::<(bool, bool)>().prop_map(|(pane, down)| Edit::Scroll(pane, down)),
        2 => any::<bool>().prop_map(Edit::Overscan),
        1 => Just(Edit::Resize),
        1 => Just(Edit::Tab),
        1 => Just(Edit::StaleBase),
    ]
}

struct Scene {
    tab: usize,
    layout: u64,
    tabs: [[Frame; 2]; 2],
}

impl Scene {
    fn new(left: u16, right: u16, rows: u16) -> Self {
        Self {
            tab: 0,
            layout: 1,
            tabs: [
                [grid(left, rows), grid(right, rows)],
                [grid(right, rows), grid(left, rows)],
            ],
        }
    }

    fn panes(&self) -> &[Frame; 2] {
        &self.tabs[self.tab]
    }

    fn edit(&mut self, op: Edit) {
        let panes = &mut self.tabs[self.tab];
        match op {
            Edit::Text(pane, row, col, wide) => {
                put_text(&mut panes[usize::from(pane)], row, col, wide)
            }
            Edit::Scroll(pane, down) => {
                let pane = &mut panes[usize::from(pane)];
                let width = usize::from(pane.cols);
                if down {
                    pane.cells_mut().rotate_right(width);
                    pane.scroll_offset += 1;
                } else {
                    pane.cells_mut().rotate_left(width);
                    pane.scroll_offset = pane.scroll_offset.saturating_sub(1);
                }
            }
            Edit::Overscan(pane) => {
                let pane = &mut panes[usize::from(pane)];
                if !pane.omit_preceding() {
                    pane.preceding = Some(PrecedingRow {
                        cells: pane.cells[..usize::from(pane.cols)].to_vec(),
                        selection: vec![],
                        cursor: None,
                    });
                    pane.scroll_fraction = 0.5;
                }
            }
            Edit::Resize => {
                let rows = if panes[0].rows == 8 { 12 } else { 8 };
                let left = if panes[0].cols == 6 { 16 } else { 6 };
                *panes = [grid(left, rows), grid(panes[1].cols, rows)];
                self.layout += 1;
            }
            Edit::Tab => self.tab ^= 1,
            Edit::StaleBase => {}
        }
    }

    fn snapshot(&self, revision: u64, base: [Option<(&EncodedCells, u64)>; 2]) -> Snapshot {
        let mut snapshot = view(
            revision,
            self.panes()
                .iter()
                .zip(base)
                .map(|(frame, old)| wire_frame(frame, old))
                .collect(),
        );
        snapshot.layout_revision = self.layout;
        snapshot.tab = self.tab;
        snapshot.tabs = self.tabs.len();
        snapshot
            .labels
            .resize(snapshot.tabs, snapshot.labels[0].clone());
        let offset = u64::try_from(self.tab * 2).unwrap();
        snapshot.active += offset;
        for pane in &mut snapshot.panes {
            pane.id += offset;
        }
        snapshot
    }
}

fn put_text(frame: &mut Frame, row: u8, col: u8, wide: bool) {
    let width = usize::from(frame.cols);
    let row = usize::from(row) % usize::from(frame.rows);
    // Replace a whole pair so a leading wide cell never loses its spacer.
    let col = usize::from(col) % (width / 2) * 2;
    let at = row * width + col;
    let glyphs = super::super::frame();
    let cells = frame.cells_mut();
    if wide {
        cells[at..at + 2].clone_from_slice(&glyphs.cells[..2]);
    } else {
        cells[at] = glyphs.cells[3].clone();
        cells[at + 1] = glyphs.cells[2].clone();
    }
    frame.selection = std::iter::once(at..=at + usize::from(wide)).collect();
    frame.input_position = Some((u16::try_from(col).unwrap(), u16::try_from(row).unwrap()));
}

fn remember(
    snapshot: &Snapshot,
    scene: &Scene,
    previous: [Option<EncodedCells>; 2],
) -> [Option<EncodedCells>; 2] {
    let mut budget = CELL_CACHE_BYTES;
    let mut previous = previous.into_iter();
    std::array::from_fn(|i| {
        snapshot.panes[i].frame.cache_encoded_cells(
            scene.panes()[i].clone(),
            previous.next().unwrap(),
            &mut budget,
        )
    })
}

fn compare_frame(got: &Frame, expected: &Frame) -> TestCaseResult {
    prop_assert_eq!((got.cols, got.rows), (expected.cols, expected.rows));
    prop_assert_eq!(&got.cells, &expected.cells);
    prop_assert_eq!(&got.selection, &expected.selection);
    prop_assert_eq!(got.input_position, expected.input_position);
    prop_assert_eq!(got.scroll_offset, expected.scroll_offset);
    prop_assert_eq!(got.scroll_fraction, expected.scroll_fraction);
    // Visibility and text/selection of the optional row are part of the view.
    let got_row = got
        .preceding
        .as_ref()
        .map(|row| (&row.cells, &row.selection));
    let expected_row = expected
        .preceding
        .as_ref()
        .map(|row| (&row.cells, &row.selection));
    prop_assert_eq!(got_row, expected_row);
    Ok(())
}

fn compare_view(got: Snapshot, full: Snapshot, scene: &Scene) -> TestCaseResult {
    prop_assert_eq!(
        (
            got.revision,
            got.tab,
            got.layout_revision,
            got.grid,
            got.active
        ),
        (
            full.revision,
            full.tab,
            full.layout_revision,
            full.grid,
            full.active
        ),
    );
    prop_assert_eq!(got.panes.len(), scene.panes().len());
    for ((got, full), expected) in got.panes.into_iter().zip(full.panes).zip(scene.panes()) {
        prop_assert_eq!((got.id, got.rect), (full.id, full.rect));
        let got = got.frame.into_frame().unwrap();
        let full = full.frame.into_frame().unwrap();
        compare_frame(&got, &full)?;
        compare_frame(&got, expected)?;
    }
    Ok(())
}

#[derive(Default)]
struct Branches {
    full: usize,
    changed_delta: usize,
    resync: usize,
}

fn run_updates(
    mut scene: Scene,
    updates: impl IntoIterator<Item = (Edit, bool)>,
) -> TestCaseResult {
    let mut receiver = ReceivedCells::default();
    let first = scene.snapshot(1, [None, None]);
    let mut previous = remember(&first, &scene, [None, None]);
    let mut shown_revision = receive(&mut receiver, &measure_wire(&first)).revision;
    let mut branches = Branches::default();
    for (revision, (op, paint)) in (2u64..).zip(updates) {
        scene.edit(op);
        let layout_changed = matches!(op, Edit::Resize | Edit::Tab);
        let stale = matches!(op, Edit::StaleBase);
        let base = if layout_changed {
            [None, None]
        } else {
            std::array::from_fn(|i| {
                previous[i]
                    .as_ref()
                    .map(|cells| (cells, revision - 1 - u64::from(stale && i == 1)))
            })
        };
        let mut sent = scene.snapshot(revision, base);
        let mut got: Snapshot = ciborium::from_reader(measure_wire(&sent).as_slice()).unwrap();
        let accepted = receiver.apply(&mut got).unwrap();
        prop_assert_eq!(accepted, !stale, "revision {}: {:?}", revision, op);
        if stale {
            prop_assert!(receiver.awaiting_full());
            sent = scene.snapshot(revision, [None, None]);
            got = receive(&mut receiver, &measure_wire(&sent));
            prop_assert!(!receiver.awaiting_full());
            branches.resync += 1;
        }
        let full = sent
            .panes
            .iter()
            .all(|pane| pane.frame.cell_delta.is_none());
        prop_assert!(!layout_changed || full);
        branches.full += usize::from(full);
        branches.changed_delta += usize::from(sent.panes.iter().any(|pane| {
            pane.frame
                .cell_delta
                .as_ref()
                .is_some_and(|delta| !delta.unchanged())
        }));
        let old = if layout_changed || stale {
            [None, None]
        } else {
            previous
        };
        previous = remember(&sent, &scene, old);

        if paint {
            // Skipped intermediate frames update only the receiver's base.
            // The eventual repaint must match a self-contained view and the source.
            prop_assert!(got.revision > shown_revision);
            shown_revision = got.revision;
            let full = scene.snapshot(revision, [None, None]);
            let full = ciborium::from_reader(measure_wire(&full).as_slice()).unwrap();
            compare_view(got, full, &scene)?;
        }
    }
    prop_assert!(branches.full >= 3);
    prop_assert!(branches.changed_delta >= 3);
    prop_assert!(branches.resync >= 1);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mixed_updates_recover_and_match_fresh_full_views(
        left in 6u16..=16,
        right in 6u16..=16,
        height in 8u16..=12,
        updates in proptest::collection::vec((edit(), any::<bool>()), 0..24),
    ) {
        // Every run hits both shifts, wide/combining text, layout changes and recovery,
        // even if shrinking gets rid of the generated tail.
        let prefix = [
            (Edit::Text(false, 1, 2, true), false),
            (Edit::Scroll(false, true), false),
            (Edit::Scroll(false, false), true),
            (Edit::Tab, true),
            (Edit::Resize, true),
            (Edit::Text(true, 2, 1, false), false),
            (Edit::StaleBase, true),
        ];
        run_updates(
            Scene::new(left, right, height),
            prefix.into_iter().chain(updates).chain([(Edit::Text(false, 0, 0, false), true)]),
        )?;
    }
}
