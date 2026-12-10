use super::*;
use crate::{
    session_frame::{WireFrame, test_frame},
    session_wire::{PaneFrame, TabSummary},
};
use serde_json::json;

fn snapshot(layout: u64, title: &str) -> Snapshot {
    let panes = (0..2)
        .map(|index| {
            let mut frame = test_frame();
            frame.title = title.into();
            PaneFrame {
                id: index + 1,
                rect: [index as u16 * 3, 0, 3, 2],
                frame: WireFrame::from_frame(&frame, &mut { laztty_core::MAX_FRAME_IMAGE_BYTES })
                    .unwrap(),
                screen_revision: Some(1),
                history_rows: 30,
            }
        })
        .collect();
    Snapshot {
        revision: 1,
        layout_revision: layout,
        grid: (6, 2),
        active: 1,
        tab: 0,
        tabs: 1,
        labels: vec![TabSummary {
            directory: String::new(),
            program: String::new(),
            program_status: None,
            progress: None,
            ssh_host: None,
        }],
        panes,
        scroll_ack: None,
        shell_events: Vec::new(),
    }
}

#[test]
fn retains_previous_scene_on_error_and_moves_equal_cell_buffers_on_success() {
    let mut previous = Scene::decode(snapshot(8, "before"), None).unwrap();
    let old = &previous.panes[0].frame;
    let viewport = old.cells.as_ptr();
    let leading = old.preceding.as_ref().unwrap().cells.as_ptr();

    let mut invalid = snapshot(8, "invalid");
    let mut wire = serde_json::to_value(&invalid.panes[1].frame).unwrap();
    wire["cells"]["dictionary"][0][3] = json!(128);
    invalid.panes[1].frame = serde_json::from_value(wire).unwrap();
    assert_eq!(
        Scene::decode(invalid, Some(&mut previous))
            .err()
            .unwrap()
            .to_string(),
        "invalid terminal cell flags"
    );
    assert_eq!(previous.panes[0].frame.cells.as_ptr(), viewport);
    assert_eq!(
        previous.panes[0]
            .frame
            .preceding
            .as_ref()
            .unwrap()
            .cells
            .as_ptr(),
        leading
    );

    let mut next = snapshot(8, "after");
    let mut first = test_frame();
    first.title = "new metadata".into();
    first.selection.clear();
    first.cursor = None;
    first.scroll_fraction = 0.75;
    next.panes[0].frame =
        WireFrame::from_frame(&first, &mut { laztty_core::MAX_FRAME_IMAGE_BYTES }).unwrap();
    let mut next = Scene::decode(next, Some(&mut previous)).unwrap();
    let frame = &next.panes[0].frame;
    assert_eq!(frame.cells.as_ptr(), viewport);
    assert_eq!(frame.preceding.as_ref().unwrap().cells.as_ptr(), leading);
    assert_eq!(frame.title, "new metadata");
    assert_eq!(frame.scroll_fraction, 0.75);
    assert!(frame.cursor.is_none());
    assert!(frame.selection.is_empty());
    assert!(previous.panes[0].frame.cells.is_empty());

    let split = Scene::decode(snapshot(9, "layout"), Some(&mut next)).unwrap();
    assert_eq!(next.panes[0].frame.cells.as_ptr(), viewport);
    assert_ne!(split.panes[0].frame.cells.as_ptr(), viewport);
}
