//! Shared inputs for cell delta regression tests and the session stream fuzzer.
use super::*;
use crate::PaneFrame;
use serde_json::json;

pub type Snapshot = crate::Snapshot<(), serde_json::Value, ()>;

pub fn grid(cols: u16, rows: u16) -> Frame {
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

pub fn wire_frame(f: &Frame, previous: Option<(&EncodedCells, u64)>) -> WireFrame {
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

pub fn base(f: &Frame) -> EncodedCells {
    let mut budget = CELL_CACHE_BYTES;
    wire_frame(f, None)
        .cache_encoded_cells(f.clone(), None, &mut budget)
        .unwrap()
}

pub fn view(revision: u64, frames: Vec<WireFrame>) -> Snapshot {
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
