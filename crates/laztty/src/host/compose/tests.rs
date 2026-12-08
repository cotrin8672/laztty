use super::*;
use laztty_core::{CursorShape, Modes};

pub(crate) fn frame(cols: u16, rows: u16, text: &str) -> Frame {
    let white = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    let black = Rgb { r: 0, g: 0, b: 0 };
    let cell = Cell {
        text: text.into(),
        fg: white,
        bg: black,
        default_background: true,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    };
    Frame {
        selection: Vec::new(),
        cursor_fg: black,
        cursor_bg: white,
        cursor_border: white,
        cols,
        rows,
        cells: vec![cell; usize::from(cols) * usize::from(rows)],
        cursor: Some(Cursor {
            blinking: true,
            col: 1,
            row: 0,
            shape: CursorShape::Block,
        }),
        input_position: Some((1, 0)),
        title: text.into(),
        user_vars: Default::default(),
        directory: None,
        scroll_offset: 0,
        scroll_fraction: 0.,
        preceding: None,
        inline_anchor: None,
        webviews: Vec::new(),
        images: Vec::new(),
        next_image_frame: None,
        default_fg: white,
        default_bg: black,
        modes: Modes::default(),
    }
}

fn pane(id: PaneId, x: u16, y: u16, w: u16, h: u16) -> PanePlacement {
    PanePlacement {
        id,
        rect: PaneRect { x, y, w, h },
    }
}

#[test]
fn split_waits_for_first_presentation_and_retries_missed_final_frame() {
    use crate::host::motion::SplitTransition;

    let before = pane(1, 0, 0, 9, 2);
    let after = vec![pane(1, 0, 0, 4, 2), pane(2, 5, 0, 4, 2)];
    let mut motion = SplitTransition::new(
        &[before],
        after,
        GridPlacement {
            viewport: (90, 40),
            origin: (0, 0),
        },
        (10, 20),
        None,
        |_| Some(frame(9, 2, "x")),
    );
    let mut displayed = None;
    let interval = Duration::from_millis(16);
    let now = Instant::now();
    let later = now + Duration::from_secs(1);
    let first = motion.as_ref().unwrap().sample(later).unwrap();
    assert_eq!(first.pane(1).unwrap().clip, Some([0, 0, 90, 40]));
    SplitTransition::after_paint(
        &mut motion,
        &mut displayed,
        Some(first),
        now,
        interval,
        false,
    );
    assert!(displayed.is_none());
    let retry = motion.as_ref().unwrap().sample(later).unwrap();
    SplitTransition::after_paint(
        &mut motion,
        &mut displayed,
        Some(retry),
        later,
        interval,
        true,
    );
    let end = later + Duration::from_secs(1);
    assert!(motion.as_ref().unwrap().sample(end).is_none());
    SplitTransition::after_paint(&mut motion, &mut displayed, None, end, interval, false);
    assert!(motion.as_ref().unwrap().deadline.is_some() && displayed.is_some());
    SplitTransition::after_paint(
        &mut motion,
        &mut displayed,
        None,
        end + interval,
        interval,
        false,
    );
    assert!(
        motion.is_none() && displayed.is_some(),
        "an occluded window must stop scheduling frames"
    );
    SplitTransition::after_paint(
        &mut motion,
        &mut displayed,
        None,
        end + interval * 2,
        interval,
        true,
    );
    assert!(motion.is_none() && displayed.is_none());
}

#[test]
fn panes_share_one_grid_with_local_cursor_and_selection_offsets() {
    let left = frame(3, 2, "L");
    let mut right = frame(4, 2, "R");
    right.selection.push(0..=2);
    let composed = compose_frames(
        (8, 2),
        2,
        vec![(pane(1, 0, 0, 3, 2), left), (pane(2, 4, 0, 4, 2), right)],
        None,
        None,
    );
    let grid = composed.frame;
    let inactive = composed.inactive_cursors;
    assert_eq!(composed.focus.as_ref().unwrap().active, [4, 0, 4, 2]);
    assert_eq!(composed.focus.as_ref().unwrap().dividers, [3, 11]);
    assert_eq!((grid.cols, grid.rows), (8, 2));
    assert_eq!(grid.cells[0].text, "L");
    assert_eq!(grid.cells[3].text, "│");
    assert_eq!(grid.cells[4].text, "R");
    assert_eq!(grid.cursor.map(|c| (c.col, c.row)), Some((5, 0)));
    assert_eq!(grid.input_position, Some((5, 0)));
    assert_eq!(grid.selection.len(), 1);
    assert_eq!(grid.selection[0], 4..=6);
    assert_eq!(inactive.len(), 1);
    assert_eq!((inactive[0].0.col, inactive[0].0.row), (1, 0));
}

#[test]
fn nested_dividers_join_and_wide_cells_do_not_bleed_between_panes() {
    let mut top = frame(4, 1, "日");
    top.cells[2].wide = true;
    let composed = compose_frames(
        (8, 3),
        1,
        vec![
            (pane(1, 0, 0, 3, 1), top),
            (pane(2, 0, 2, 3, 1), frame(3, 1, "B")),
            (pane(3, 4, 0, 4, 3), frame(4, 3, "C")),
        ],
        None,
        None,
    );
    let grid = composed.frame;
    assert_eq!(grid.cells[8].text, "─");
    assert_eq!(grid.cells[11].text, "┤");
    assert_eq!(grid.cells[3].text, "│");
    assert!(grid.cells[2].text.is_empty() && !grid.cells[2].wide);
    assert_eq!(grid.cells[4].text, "C");
}
