use super::*;
use crate::PaneFrame;

// No terminal process, tab implementation or WebView is needed to reconstruct cells.
type Snapshot = crate::Snapshot<(), serde_json::Value, ()>;

mod sequences;

fn grid(cols: u16, rows: u16) -> Frame {
    let mut f = frame();
    f.cols = cols;
    f.rows = rows;
    f.cells = Arc::new(
        (0..usize::from(cols) * usize::from(rows))
            .map(|i| {
                let mut cell = f.cells[2].clone();
                // Numbered rows ensure movement changes the cell positions.
                let row = i / usize::from(cols);
                let col = i % usize::from(cols);
                cell.text = format!("{row:03}")
                    .chars()
                    .nth(col % 3)
                    .unwrap()
                    .to_string()
                    .into();
                cell
            })
            .collect(),
    );
    f.selection.clear();
    f.input_position = Some((0, 0));
    f.cursor.as_mut().unwrap().col = 0;
    f.cursor.as_mut().unwrap().row = 0;
    f.preceding = None;
    f.scroll_fraction = 0.;
    f.images.clear();
    f.webviews.clear();
    f.next_image_frame = None;
    f
}

fn wire_frame(f: &Frame, previous: Option<(&EncodedCells, u64)>) -> WireFrame {
    let mut value = WireFrame::encode_for_view(
        f,
        &mut 0,
        previous.map(|(cells, _)| cells),
        None,
        &mut Vec::new(),
        previous.map(|(_, rev)| rev),
    )
    .unwrap();
    value.cache_cells = true;
    value
}

fn base(f: &Frame) -> EncodedCells {
    let mut budget = CELL_CACHE_BYTES;
    wire_frame(f, None)
        .cache_encoded_cells(f.clone(), None, &mut budget)
        .unwrap()
}

fn view(revision: u64, frames: Vec<WireFrame>) -> Snapshot {
    let mut x = 0;
    let height = frames[0].rows;
    let panes = frames
        .into_iter()
        .enumerate()
        .map(|(i, frame)| {
            let rect = [x, 0, frame.cols, frame.rows];
            x += frame.cols;
            PaneFrame {
                id: i as u64 + 1,
                rect,
                frame,
                history_rows: 400,
                screen_revision: Some(revision),
            }
        })
        .collect();
    Snapshot {
        surfaces: vec![],
        revision,
        layout_revision: 31,
        grid: (x, height),
        active: 1,
        tab: 0,
        tabs: 1,
        labels: vec![json!({"directory": "", "program": "", "program_status": null})],
        panes,
        dormant: vec![],
        scroll_ack: None,
        shell_events: vec![],
    }
}

fn measure_wire(snapshot: &Snapshot) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(snapshot, &mut bytes).unwrap();
    bytes
}

fn receive(rx: &mut ReceivedCells, bytes: &[u8]) -> Snapshot {
    let mut snapshot = ciborium::from_reader(bytes).unwrap();
    assert!(rx.apply(&mut snapshot).unwrap());
    snapshot
}

fn frames(view: Snapshot) -> Vec<Frame> {
    view.panes
        .into_iter()
        .map(|pane| pane.frame.into_frame().unwrap())
        .collect()
}

#[test]
fn changed_row_and_unchanged_sibling_round_trip_while_intermediate_views_are_not_painted() {
    let mut active = grid(120, 20);
    let sibling = grid(64, 20);
    let mut rx = ReceivedCells::default();
    let first = wire_frame(&active, None);
    let mut budget = CELL_CACHE_BYTES;
    let mut prior = first
        .cache_encoded_cells(active.clone(), None, &mut budget)
        .unwrap();
    let old_frames = frames(receive(
        &mut rx,
        &measure_wire(&view(100, vec![first, wire_frame(&sibling, None)])),
    ));
    let sibling_prior = base(&sibling);

    for revision in 101..104 {
        // Wide/combining text and styles must survive the patch, not just ASCII.
        active.cells_mut()[19 * 120 + revision as usize % 120] = frame().cells[0].clone();
        let next = wire_frame(&active, Some((&prior, revision - 1)));
        let unchanged = wire_frame(&sibling, Some((&sibling_prior, revision - 1)));
        assert_eq!(next.cell_delta.as_ref().unwrap().base, revision - 1);
        assert!(unchanged.cell_delta.is_some());
        let full = measure_wire(&view(
            revision,
            vec![wire_frame(&active, None), wire_frame(&sibling, None)],
        ));
        let mut budget = CELL_CACHE_BYTES;
        prior = next
            .cache_encoded_cells(active.clone(), Some(prior), &mut budget)
            .unwrap();
        let patch = measure_wire(&view(revision, vec![next, unchanged]));
        assert!(patch.len() < full.len() / 2);
        let got = receive(&mut rx, &patch);
        if revision < 103 {
            drop(got);
            continue;
        }
        let got = frames(got);
        assert_eq!(got[0].cells, active.cells);
        assert_eq!(got[1].cells, sibling.cells);
        assert!(Arc::ptr_eq(&got[1].cells, &old_frames[1].cells));
        assert_ne!(old_frames[0].cells, got[0].cells);
    }
}

#[test]
fn scroll_patches_each_direction_plus_overscan_and_metadata() {
    for left in [true, false] {
        let mut content = grid(24, 36);
        content.preceding = Some(PrecedingRow {
            cells: content.cells[..24].to_vec(),
            selection: Vec::new(),
            cursor: None,
        });
        content.scroll_fraction = 0.2;
        let mut rx = ReceivedCells::default();
        let initial = frames(receive(
            &mut rx,
            &measure_wire(&view(5, vec![wire_frame(&content, None)])),
        ));
        let prior = base(&content);
        if left {
            content.cells_mut().rotate_left(24);
        } else {
            content.cells_mut().rotate_right(24);
        }
        content.preceding.as_mut().unwrap().cells[3].text = "書".into();
        content.scroll_fraction = 0.6;
        content.selection = vec![6..=8, 38..=40];
        let delta = wire_frame(&content, Some((&prior, 5)));
        let patch = serde_json::to_value(&delta).unwrap();
        assert_eq!(patch["cell_delta"]["shift"], if left { 1 } else { -1 });
        assert_eq!(patch["cell_delta"]["rows"].as_array().unwrap().len(), 2);
        let output = frames(receive(&mut rx, &measure_wire(&view(6, vec![delta]))));
        let rows = output[0].row_delta.as_ref().unwrap();
        assert!(rows.connects(
            &Arc::downgrade(&initial[0].cells),
            &Arc::downgrade(&output[0].cells),
            (24, 36)
        ));
        assert_eq!(rows.source(15), Some(if left { 16 } else { 14 }));
        assert_eq!(rows.source(if left { 35 } else { 0 }), None);
        assert_eq!(output[0].cells, content.cells);
        assert_eq!(output[0].selection, content.selection);
        assert_eq!(output[0].input_position, content.input_position);
        assert_eq!(output[0].scroll_fraction, 0.6);
        assert_eq!(
            output[0].preceding.as_ref().unwrap().cells,
            content.preceding.as_ref().unwrap().cells
        );
    }
}

#[test]
fn overscan_at_the_cache_limit_keeps_sender_and_receiver_in_sync() {
    let budget_cells = CELL_CACHE_BYTES / size_of::<Cell>();
    let height = budget_cells / 4096 - 1;
    // Leave room for the other pane and the small run table, but not for
    // the large pane's preceding row to be counted a second time.
    let width = (budget_cells - 2048) / (height + 1);
    let mut large = grid(2, 2);
    let mut blank = large.cells[0].clone();
    blank.text = "".into();
    large.cols = width as u16;
    large.rows = height as u16;
    large.cells = Arc::new(vec![blank.clone(); width * height]);
    large.preceding = Some(PrecedingRow {
        cells: vec![blank; width],
        selection: Vec::new(),
        cursor: None,
    });
    let mut content = [large, grid(16, height as u16)];
    let mut prior = [None, None];
    let mut rx = ReceivedCells::default();

    for revision in 10..13 {
        content[1].cells_mut()[0].text = if revision == 11 { "x" } else { "z" }.into();
        let mut remaining = CELL_CACHE_BYTES;
        let panes: Vec<_> = content
            .iter()
            .zip(&mut prior)
            .map(|(f, prev)| {
                let mut wire = wire_frame(f, prev.as_ref().map(|p| (p, revision - 1)));
                *prev = wire.cache_encoded_cells(f.clone(), prev.take(), &mut remaining);
                wire.cache_cells = prev.is_some();
                wire
            })
            .collect();
        if revision > 10 {
            assert!(
                panes[1].cell_delta.is_some(),
                "small pane should use a patch"
            );
        }
        let bytes = measure_wire(&view(revision, panes));
        let mut snapshot = ciborium::from_reader(bytes.as_slice()).unwrap();
        assert!(
            rx.apply(&mut snapshot).unwrap(),
            "revision {revision} lost its base"
        );
        let got = frames(snapshot);
        assert_eq!(got[0].cells, content[0].cells);
        assert_eq!(got[1].cells, content[1].cells);
    }
}

#[test]
fn missing_or_mismatched_base_recovers_with_full_view() {
    let old = grid(40, 20);
    let prior = base(&old);
    let mut new = old.clone();
    new.cells_mut()[7].text = "new".into();
    let full_view = measure_wire(&view(10, vec![wire_frame(&old, None)]));
    let layout = 31;
    for fault in ["fresh", "revision", "layout", "tab", "pane", "rect", "grid"] {
        let mut rx = ReceivedCells::default();
        if fault != "fresh" {
            receive(&mut rx, &full_view);
        }
        let mut next = view(
            12,
            vec![wire_frame(
                &new,
                Some((&prior, if fault == "revision" { 11 } else { 10 })),
            )],
        );
        match fault {
            "layout" => next.layout_revision = layout + 1,
            "tab" => next.tab += 1,
            "pane" => next.panes[0].id = 22,
            "rect" => next.panes[0].rect[0] += 1,
            "grid" => next.grid.0 += 1,
            _ => (),
        }
        assert!(!rx.apply(&mut next).unwrap(), "{fault}");
        assert!(next.panes.remove(0).frame.into_frame().is_err(), "{fault}");
        let replacement = measure_wire(&view(12, vec![wire_frame(&new, None)]));
        assert_eq!(frames(receive(&mut rx, &replacement))[0].cells, new.cells);
        assert_eq!(
            frames(receive(
                &mut rx,
                &measure_wire(&view(13, vec![wire_frame(&new, Some((&base(&new), 12)))]))
            ))[0]
                .cells,
            new.cells
        );
    }
}

#[test]
fn full_frame_fallback_for_resize_overscan_change_and_large_repaint() {
    let old = grid(48, 24);
    let prior = base(&old);
    let mut repaint = old.clone();
    for cell in repaint.cells_mut() {
        cell.text = "Z".into();
    }
    let mut overscan = old.clone();
    overscan.preceding = Some(PrecedingRow {
        cells: old.cells[..48].to_vec(),
        selection: vec![],
        cursor: None,
    });
    for f in [grid(51, 24), overscan, repaint, grid(48, 25)] {
        let encoded = wire_frame(&f, Some((&prior, 2)));
        assert!(encoded.cell_delta.is_none());
        assert_eq!(encoded.into_frame().unwrap().cells, f.cells);
    }
    let legacy = WireFrame::encode(&old, &mut 0, Some(&prior)).unwrap();
    let value = serde_json::to_value(&legacy).unwrap();
    assert!(value.get("cell_delta").is_none());
    assert!(value.get("cache_cells").is_none());
    assert_eq!(legacy.into_frame().unwrap().cells, old.cells);
}

#[test]
fn invalid_delta_rows_dimensions_and_text_require_one_full_recovery() {
    let old = grid(36, 18);
    let prior = base(&old);
    let mut new = old.clone();
    new.cells_mut()[4].text = "z".into();
    let baseline = measure_wire(&view(10, vec![wire_frame(&old, None)]));
    let replacement = measure_wire(&view(11, vec![wire_frame(&new, None)]));
    for (key, invalid) in [
        ("shift", json!(2)),
        ("shift", json!(1)), // no replacement for the edge
        ("rows", json!([1, 1])),
        ("rows", json!([18])), // no preceding row
        ("rows", json!([250])),
        ("rows", json!([])), // inconsistent run table length
        ("text_bytes", json!(7)),
        ("text_bytes", json!(MAX_FRAME_TEXT_BYTES + 1)),
    ] {
        let mut rx = ReceivedCells::default();
        receive(&mut rx, &baseline);
        let mut json = serde_json::to_value(wire_frame(&new, Some((&prior, 10)))).unwrap();
        json["cell_delta"][key] = invalid;
        let mut bad = view(11, vec![serde_json::from_value(json).unwrap()]);
        assert!(!rx.apply(&mut bad).unwrap(), "{key}");
        assert_eq!(frames(receive(&mut rx, &replacement))[0].cells, new.cells);
    }
    let mut rx = ReceivedCells::default();
    receive(&mut rx, &baseline);
    let mut json = serde_json::to_value(wire_frame(&new, Some((&prior, 10)))).unwrap();
    json["rows"] = json!(19);
    let mut bad = view(11, vec![serde_json::from_value(json).unwrap()]);
    bad.grid = (36, 18);
    bad.panes[0].rect = [0, 0, 36, 18];
    assert!(!rx.apply(&mut bad).unwrap());
    // The next request explicitly asks for a full view. Another patch
    // cannot recover it and must not initiate an endless resync loop.
    let mut unexpected_patch = view(11, vec![wire_frame(&new, Some((&prior, 10)))]);
    assert!(rx.apply(&mut unexpected_patch).is_err());
}

#[test]
fn patched_view_matches_full_view_over_mixed_row_updates() {
    let mut content = grid(36, 18);
    let mut rx = ReceivedCells::default();
    let mut prior = None;
    let mut seed = 27_u32;
    let mut deltas = 0;
    for rev in 1..=120 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let index = seed as usize % content.cells.len();
        match rev % 6 {
            0 => content.cells_mut()[index].underline = frame().cells[3].underline,
            1 => content.cells_mut()[index].text = "e\u{301} 長い絵文字 👩\u{200d}💻".into(),
            2 => content.cells_mut().rotate_left(36),
            3 => content.cells_mut().rotate_right(36),
            4 => {
                let row = content.cells[..36].to_vec();
                content.preceding = Some(PrecedingRow {
                    cells: row,
                    selection: std::iter::once(0..=2).collect(),
                    cursor: None,
                });
                content.scroll_fraction = 0.25;
            }
            _ => {
                content.omit_preceding();
                content.input_position = Some(((index % 36) as u16, (index / 36) as u16));
            }
        }
        let frame = wire_frame(&content, prior.as_ref().map(|cells| (cells, rev - 1)));
        deltas += usize::from(frame.cell_delta.is_some());
        let mut budget = CELL_CACHE_BYTES;
        prior = frame.cache_encoded_cells(content.clone(), prior, &mut budget);
        let reconstructed = frames(receive(&mut rx, &measure_wire(&view(rev, vec![frame]))));
        let full = wire_frame(&content, None).into_frame().unwrap();
        assert_eq!(reconstructed[0].cells, full.cells, "revision {rev}");
        assert_eq!(reconstructed[0].input_position, full.input_position);
        assert_eq!(reconstructed[0].scroll_fraction, full.scroll_fraction);
        assert_eq!(
            reconstructed[0]
                .preceding
                .as_ref()
                .map(|r| (&r.cells, &r.selection)),
            full.preceding.as_ref().map(|r| (&r.cells, &r.selection))
        );
    }
    assert!(deltas >= 60, "expected to exercise changed rows and shifts");
}
