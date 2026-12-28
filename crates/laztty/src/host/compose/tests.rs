use super::*;
use laztty_terminal_api::{CursorShape, Modes, PrecedingRow};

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
        cells: std::sync::Arc::new(vec![cell; usize::from(cols) * usize::from(rows)]),
        cursor: Some(Cursor {
            blinking: true,
            col: 1,
            row: 0,
            shape: CursorShape::Block,
        }),
        extra_cursors: Vec::new(),
        input_position: Some((1, 0)),
        title: text.into(),
        user_vars: Default::default(),
        progress: None,
        directory: None,
        scroll_offset: 0,
        scroll_fraction: 0.,
        preceding: None,
        webviews: Vec::new(),
        sized_text: Vec::new(),
        images: Vec::new(),
        row_delta: None,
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
        false,
        |_| Some(frame(9, 2, "x")),
    );
    let mut displayed = None;
    let interval = Duration::from_millis(16);
    let now = Instant::now();
    let later = now + Duration::from_secs(1);
    let first = motion.as_ref().unwrap().sample(later).unwrap();
    assert_eq!(
        first.pane(1).unwrap().clip,
        Some(ExtentRect::from_xywh([0, 0, 90, 40]))
    );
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
fn motion_off_cancels_an_active_split_and_disables_cursor_animation() {
    let before = pane(1, 0, 0, 9, 2);
    let after = vec![pane(1, 0, 0, 4, 2), pane(2, 5, 0, 4, 2)];
    let mut transition = crate::host::motion::SplitTransition::new(
        &[before],
        after,
        GridPlacement {
            viewport: (90, 40),
            origin: (0, 0),
        },
        (10, 20),
        None,
        false,
        |_| Some(frame(9, 2, "x")),
    );
    assert!(
        transition
            .as_ref()
            .unwrap()
            .sample(Instant::now())
            .is_some()
    );
    let mut renderer = laztty_render::Renderer::new_offscreen(90, 40, 96, 1.0, 12.0).unwrap();
    let mut enabled = true;
    assert!(!crate::window_state::apply_setting_change(
        &mut enabled,
        true,
        &mut transition,
        &mut renderer,
    ));
    assert!(!enabled);
    assert!(transition.is_none());

    let cursor = PaintCursor {
        focused: true,
        composing: false,
        blink_rate: 0,
        compose_color: None,
        cursor_color: None,
        animate: enabled,
        jump_trail: true,
        copy_mode: false,
        pin_copy_cursor: false,
        frame_interval: Duration::from_millis(16),
    };
    assert!(cursor.animation(1, &frame(9, 2, "x"), false).is_none());
}

#[test]
fn stationary_scroll_background_tracks_palette_size_and_copy_on_write() {
    let stationary = |width, bg| {
        let mut f = frame(width, 2, "x");
        f.default_bg = bg;
        f.preceding = Some(PrecedingRow {
            cells: f.cells[..usize::from(width)].to_vec(),
            selection: vec![],
            cursor: None,
        });
        scroll_pane(pane(1, 0, 0, width, 2), &mut f, 3, true).unwrap();
        f
    };
    let dark = Rgb { r: 1, g: 2, b: 3 };
    let mut a = stationary(4, dark);
    let b = stationary(4, dark);
    assert!(std::sync::Arc::ptr_eq(&a.cells, &b.cells));
    a.cells_mut()[0].text = "error".into();
    assert!(stationary(4, dark).cells[0].text.is_empty());
    let light = Rgb { r: 210, ..dark };
    assert_eq!(stationary(4, light).cells[0].bg, light);
    assert_eq!(stationary(5, light).cells.len(), 10);
    assert_eq!(b.cells[0].bg, dark);
}

#[test]
fn panes_share_one_grid_with_local_cursor_and_selection_offsets() {
    let left = frame(3, 2, "L");
    let mut right = frame(4, 2, "R");
    right.selection.push(0..=2);
    let composed = compose_frames(
        &mut SplitBuffers::default(),
        (8, 2),
        2,
        vec![(pane(1, 0, 0, 3, 2), left), (pane(2, 4, 0, 4, 2), right)],
        None,
        None,
        false,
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
fn card_gutter_keeps_divider_hit_cells_without_drawing_box_characters() {
    let panes = vec![
        (pane(1, 0, 0, 2, 1), frame(2, 1, "A")),
        (pane(2, 3, 0, 2, 1), frame(2, 1, "B")),
    ];
    let composed = compose_frames(
        &mut SplitBuffers::default(),
        (5, 1),
        1,
        panes,
        None,
        None,
        true,
    );
    assert_eq!(composed.focus.unwrap().dividers, [2]);
    assert!(composed.frame.cells[2].text.is_empty());
    assert_eq!(composed.frame.cells[3].text, "B");
}

#[test]
fn card_split_keeps_the_stationary_sibling_background() {
    use crate::host::split_motion::SplitAnimation;

    let left = pane(1, 0, 0, 4, 5);
    let right = pane(2, 5, 0, 4, 5);
    let top_left = pane(1, 0, 0, 4, 2);
    let bottom_left = pane(3, 0, 3, 4, 2);
    let body = GridPlacement {
        viewport: (82, 90),
        origin: (14, 14),
    };
    let cell_size = (6, 10);
    let sibling_bg = Rgb {
        r: 19,
        g: 37,
        b: 81,
    };
    let mut sibling = frame(4, 5, "R");
    sibling.default_bg = sibling_bg;
    let split = SplitAnimation::new_with_cards(
        &[left, right],
        &[top_left, right, bottom_left],
        body,
        cell_size,
        None,
        true,
        |_| Some(frame(4, 5, "L")),
    )
    .unwrap();

    let compose = |split: Option<&SplitFrame>| {
        compose_viewport(
            &mut SplitBuffers::default(),
            Viewport {
                body,
                cell_size,
                grid: (9, 5),
                active: bottom_left.id,
                split_color: None,
                cards: true,
            },
            vec![
                (top_left, frame(4, 2, "L")),
                (right, sibling.clone()),
                (bottom_left, frame(4, 2, "N")),
            ],
            split,
            |_| false,
            |_, _, _| {},
        )
    };

    let settled = compose(None);
    let focus = settled.focus.as_ref().unwrap();
    assert!(focus.backgrounds.iter().any(|pane| {
        pane.rect == [5, 0, 4, 5] && pane.color == sibling_bg && pane.rect != focus.active
    }));
    assert_eq!(settled.frame.cells[5].text, "R");

    for progress in [0., 0.5] {
        let motion = split.sample(progress);
        let animated = compose(Some(&motion));
        let sibling_layers: Vec<_> = animated
            .split
            .backgrounds
            .iter()
            .filter(|pane| pane.clip == [44, 14, 24, 50])
            .map(|pane| (pane.color, pane.active))
            .collect();
        assert_eq!(sibling_layers, [(sibling_bg, false)]);
        assert_eq!(animated.frame.cells[5].text, "R");
    }
}

#[test]
fn split_workspace_clears_old_cells_and_occupancy_before_reuse() {
    let mut scratch = SplitBuffers::default();
    let compose = |scratch: &mut SplitBuffers, x| {
        compose_frames(
            scratch,
            (5, 1),
            1,
            vec![
                (pane(1, 0, 0, 2, 1), frame(2, 1, "L")),
                (pane(2, x, 0, 2, 1), frame(2, 1, "R")),
            ],
            None,
            None,
            true,
        )
    };
    let mut first = compose(&mut scratch, 2);
    let ptr = first.frame.cells.as_ptr();
    scratch.recycle(&mut first.frame);
    let mut second = compose(&mut scratch, 3);
    assert_eq!(ptr, second.frame.cells.as_ptr());
    assert_eq!(second.focus.unwrap().dividers, [2]);
    assert!(second.frame.cells[2].text.is_empty());
    let held = second.frame.cells.clone();
    scratch.recycle(&mut second.frame);
    let next = compose(&mut scratch, 2);
    assert_eq!(next.frame.cells[2].text, "R");
    assert!(held[2].text.is_empty());
}

#[test]
fn nested_dividers_join_and_wide_cells_do_not_bleed_between_panes() {
    let mut top = frame(4, 1, "日");
    top.cells_mut()[2].wide = true;
    let composed = compose_frames(
        &mut SplitBuffers::default(),
        (8, 3),
        1,
        vec![
            (pane(1, 0, 0, 3, 1), top),
            (pane(2, 0, 2, 3, 1), frame(3, 1, "B")),
            (pane(3, 4, 0, 4, 3), frame(4, 3, "C")),
        ],
        None,
        None,
        false,
    );
    let grid = composed.frame;
    assert_eq!(grid.cells[8].text, "─");
    assert_eq!(grid.cells[11].text, "┤");
    assert_eq!(grid.cells[3].text, "│");
    assert!(grid.cells[2].text.is_empty() && !grid.cells[2].wide);
    assert_eq!(grid.cells[4].text, "C");
}

#[test]
fn split_clips_composed_history_layers_and_hides_the_new_caret_until_visible() {
    use crate::host::split_motion::SplitAnimation;
    use laztty_terminal_api::{Image, ImageLayer, ImagePlacement, WebviewPlacement};
    use std::sync::Arc;

    let body = GridPlacement {
        origin: (0, 4),
        viewport: (93, 52),
    };
    let cell_size = (9, 16);
    let before = [pane(1, 0, 0, 10, 3)];
    let new = pane(2, 0, 0, 4, 3);
    let source = pane(1, 5, 0, 5, 3);
    let source_bg = Rgb {
        r: 14,
        g: 29,
        b: 42,
    };
    let mut retained = frame(10, 3, "S");
    retained.default_bg = source_bg;
    retained.preceding = Some(PrecedingRow {
        cursor: None,
        cells: frame(10, 1, "P").take_cells(),
        selection: std::iter::once(0..=0).collect(),
    });
    retained.selection.push(1..=1);
    retained.scroll_fraction = 5. / 16.;
    retained.webviews.push(WebviewPlacement {
        id: "history-view".into(),
        col: 2,
        row: -1,
        cols: 3,
        rows: 2,
        ..Default::default()
    });
    retained.images.push(ImagePlacement {
        image: Image {
            id: 7,
            generation: 1,
            width: 1,
            height: 1,
            rgba: Arc::from([255, 0, 0, 255]),
        },
        layer: ImageLayer::AboveText,
        z: 0,
        col: 1,
        row: 1,
        offset: [2, 3],
        size: [8, 9],
        source: [0, 0, 1, 1],
    });
    let split = SplitAnimation::new(&before, &[new, source], body, cell_size, None, |id| {
        assert_eq!(id, source.id);
        Some(retained)
    })
    .unwrap();

    let compose = |progress| {
        let motion = split.sample(progress);
        let mut surface_rows = Vec::new();
        let composed = compose_viewport(
            &mut SplitBuffers::default(),
            Viewport {
                cards: false,
                body,
                cell_size,
                grid: (10, 3),
                active: new.id,
                split_color: None,
            },
            vec![
                (new, frame(4, 3, "N")),
                (source, motion.source_frame(source.id).unwrap().clone()),
            ],
            Some(&motion),
            |_| true,
            |id, frame, offset| {
                if let Some(anchor) = frame.webviews.first() {
                    surface_rows.push((id, anchor.row, offset));
                }
            },
        );
        (composed, surface_rows)
    };

    let (initial, _) = compose(0.);
    assert_eq!(initial.split.layers().panes.len(), 1);
    assert_eq!(initial.split.layers().panes[0].clip, [0, 4, 90, 48]);
    assert!(initial.split.layers().dividers.is_empty());
    assert!(initial.split.active.is_none());
    assert!(initial.frame.input_position.is_none());

    let (midway, surface_rows) = compose(0.5);
    let layers = midway.split.layers();
    let active = &layers.panes[midway.split.active.unwrap()];
    assert_eq!(active.clip, [0, 4, 18, 48]);
    assert_eq!(active.frame.cells[0].text, "N");
    assert_eq!(active.frame.input_position, Some((1, 0)));

    let old = layers.panes.iter().find(|pane| !pane.active).unwrap();
    assert_eq!(old.clip, [23, 4, 67, 48]);
    assert_eq!(old.origin, (23, -7));
    assert_eq!(old.frame.cells[0].text, "P");
    assert_eq!(old.frame.cells[10].text, "S");
    assert_eq!(old.frame.selection, [0..=0, 11..=11]);
    assert_eq!(
        old.frame.cursor.map(|cursor| (cursor.col, cursor.row)),
        Some((1, 1))
    );

    assert_eq!(layers.dividers[0].clip, [18, 4, 5, 48]);
    let background = layers
        .backgrounds
        .iter()
        .find(|bg| bg.clip == old.clip)
        .unwrap();
    assert_eq!(background.color, source_bg);
    assert!(!background.active);
    let image = &midway.images.placements[0];
    assert_eq!(image.clip, old.clip);
    assert_eq!(image.origin, (34, 28));
    assert_eq!(surface_rows, [(source.id, -1, 5)]);
    assert!(midway.scrolled.is_empty());
    assert!(midway.frame.cursor.is_none());
    assert!(midway.frame.cells.iter().all(|cell| cell.text.is_empty()));
}

#[test]
fn scrolling_preserves_shared_glyphs_and_moves_unique_ones() {
    for shared in [false, true] {
        let mut source = frame(3, 2, "e\u{301}");
        source.preceding = Some(PrecedingRow {
            cells: frame(3, 1, "top").cells.as_ref().clone(),
            selection: vec![],
            cursor: None,
        });
        let original = shared.then(|| source.cells.clone());
        let moving = scroll_pane(pane(1, 0, 0, 3, 2), &mut source, 1, true).unwrap();
        assert_eq!(moving.frame.cells.len(), 9);
        assert!(moving.frame.cells[..3].iter().all(|c| c.text == "top"));
        assert!(moving.frame.cells[3..].iter().all(|c| c.text == "e\u{301}"));
        if let Some(original) = original {
            assert_eq!(original.as_slice(), &moving.frame.cells[3..]);
        }
        assert!(source.cells.iter().all(|c| c.text.is_empty()));
    }
}

#[test]
fn copy_cursor_can_animate_in_history_and_pins_only_during_the_edge_scroll() {
    let mut cursor = PaintCursor {
        focused: true,
        composing: false,
        blink_rate: 0,
        compose_color: None,
        cursor_color: None,
        animate: true,
        jump_trail: true,
        copy_mode: true,
        pin_copy_cursor: false,
        frame_interval: Duration::from_millis(16),
    };
    let placement = pane(3, 2, 4, 6, 5);
    let body = GridPlacement {
        viewport: (180, 200),
        origin: (0, 4),
    };
    let mut frame = frame(6, 5, "X");
    frame.scroll_offset = 42;
    frame.scroll_fraction = 0.5;
    let animation = cursor.animation(placement.id, &frame, true).unwrap();
    assert!(!animation.jump_trail);
    assert_eq!(animation.cursor.map(|c| (c.col, c.row)), Some((1, 0)));

    cursor.copy_mode = false;
    assert!(cursor.animation(placement.id, &frame, true).is_none());
    cursor.copy_mode = true;
    cursor.animate = false;
    assert!(cursor.animation(placement.id, &frame, true).is_none());

    let cells = frame.cells[..6].to_vec();
    frame.preceding = Some(PrecedingRow {
        cells,
        selection: Vec::new(),
        cursor: None,
    });
    let mut pane = scroll_pane(placement, &mut frame, 8, true).unwrap();
    let cell = (9, 16);
    assert_eq!(pane.frame.cursor.unwrap().row, 1);
    assert_eq!(
        viewport_cursor_position(&pane, body, cell),
        Some([27., 68.])
    );
    // The same logical row would move with the manually scrolled text.
    let origin_y = body.origin.1 + 4 * 16 + pane.offset as i32 - 16;
    assert_eq!(
        origin_y + i32::from(pane.frame.cursor.unwrap().row) * 16,
        76
    );
    pane.offset = 13;
    assert_eq!(
        viewport_cursor_position(&pane, body, cell),
        Some([27., 68.])
    );
}

#[test]
fn closing_viewport_draws_detached_ink_without_placing_its_surfaces() {
    use crate::host::split_motion::SplitAnimation;

    let top = pane(1, 0, 0, 4, 2);
    let bottom = pane(3, 0, 3, 4, 2);
    let right = pane(2, 5, 0, 4, 5);
    let left = pane(1, 0, 0, 4, 5);
    let body = GridPlacement {
        viewport: (82, 90),
        origin: (14, 14),
    };
    let cell_size = (6, 10);
    let motion = SplitAnimation::close(
        &[top, bottom, right],
        &[left, right],
        body,
        cell_size,
        None,
        true,
        |id| {
            let text = match id {
                1 => "previous",
                3 => "retired",
                _ => panic!("stationary content should not be captured"),
            };
            Some(frame(4, 2, text))
        },
    )
    .unwrap()
    .sample(0.5);
    let mut routed = Vec::new();
    let composed = compose_viewport(
        &mut SplitBuffers::default(),
        Viewport {
            cards: true,
            body,
            cell_size,
            grid: (9, 5),
            active: left.id,
            split_color: None,
        },
        vec![
            (left, motion.source_frame(left.id).unwrap().clone()),
            (right, frame(4, 5, "stationary")),
        ],
        Some(&motion),
        |_| false,
        |id, _, _| routed.push(id),
    );
    assert_eq!(routed, [left.id, right.id]);
    let fade = composed.split.layers().fading.unwrap();
    assert_eq!(
        (fade.pane, fade.clip, fade.opacity),
        (bottom.id, [20, 54, 12, 10], 0.5)
    );
    let retiring = composed
        .split
        .panes
        .iter()
        .find(|pane| pane.clip == fade.clip)
        .unwrap();
    assert_eq!(retiring.frame.cells[0].text, "retired");
    assert!(retiring.frame.cursor.is_none());
    let expanding = &composed.split.panes[composed.split.active.unwrap()];
    assert_eq!(expanding.clip, [14, 14, 24, 35]);
    assert_eq!(expanding.frame.rows, 2);
    assert_eq!(expanding.frame.cells[0].text, "previous");
    assert_eq!(composed.frame.cells[5].text, "stationary");
}

#[test]
fn color_frame_selection_with_empty_selection_preserves_shared_cells() {
    let shared = frame(4, 2, "A");
    let mut cloned = shared.clone();
    super::color_frame_selection(&mut cloned, &crate::config::Palette::default());
    assert!(std::sync::Arc::ptr_eq(&shared.cells, &cloned.cells));
}

#[test]
fn extra_cursors_offset_in_split_panes_and_animate_when_main_cursor_is_hidden() {
    use laztty_terminal_api::ExtraCursor;

    let extra = |col, row, border| ExtraCursor {
        col,
        row,
        shape: CursorShape::Beam,
        blinking: true,
        fg: Rgb { r: 0, g: 0, b: 0 },
        bg: border,
        border,
    };
    let mut left = frame(3, 2, "L");
    let mut right = frame(4, 2, "R");
    let left_color = Rgb {
        r: 10,
        g: 20,
        b: 30,
    };
    let right_color = Rgb {
        r: 40,
        g: 50,
        b: 60,
    };
    left.extra_cursors.push(extra(2, 1, left_color));
    right.extra_cursors.push(extra(1, 1, right_color));
    right.cursor = None;

    let composed = compose_frames(
        &mut SplitBuffers::default(),
        (8, 2),
        2,
        vec![(pane(1, 0, 0, 3, 2), left), (pane(2, 4, 0, 4, 2), right)],
        None,
        None,
        false,
    );
    assert_eq!(composed.frame.extra_cursors.len(), 1);
    assert_eq!(
        (
            composed.frame.extra_cursors[0].col,
            composed.frame.extra_cursors[0].row
        ),
        (5, 1)
    );
    assert!(
        composed
            .inactive_cursors
            .iter()
            .any(|&(c, color)| (c.col, c.row) == (2, 1) && color == left_color)
    );

    let paint_cursor = PaintCursor {
        focused: true,
        composing: false,
        blink_rate: 0,
        compose_color: None,
        cursor_color: None,
        animate: true,
        jump_trail: true,
        copy_mode: false,
        pin_copy_cursor: false,
        frame_interval: Duration::from_millis(16),
    };
    let animation = paint_cursor
        .animation(2, &composed.frame, false)
        .expect("extra cursors animate even when main cursor is hidden");
    assert!(animation.cursor.is_none());
    assert_eq!(animation.extra_cursors.len(), 1);
    assert_eq!(
        (
            animation.extra_cursors[0].col,
            animation.extra_cursors[0].row
        ),
        (5, 1)
    );
}
