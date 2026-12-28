use super::{BG, FG, Offscreen, TestResult, cell};
use crate::{
    CursorAnimation, GridPlacement, PaneFocus,
    cursor_animation::{Motion, Target},
    rune_font::RuneFont,
    rune_grid::{GridCursor, GridCursors, GridPane},
    test_support::fixture_frame,
};
use laztty_display::{Cursor, CursorShape, Rgb, Underline, UnderlineStyle};
use std::time::{Duration, Instant};

#[test]
fn jump_trail_draws_only_inside_the_active_pane_and_never_in_place_of_the_caret() -> TestResult {
    let font = RuneFont::new(96, Some("Consolas"), 11., true)?;
    let mut gpu = Offscreen::with_adapter(font, true)?;
    let (cw, ch) = gpu.font.cell_size();
    let cols = 10;
    let cells = vec![cell(""); usize::from(cols) * 2];
    let active = GridCursor {
        cursor: Cursor {
            col: 6,
            row: 1,
            shape: CursorShape::Block,
            blinking: false,
        },
        foreground: BG,
        background: FG,
        border: FG,
        focused: true,
    };
    let focus = PaneFocus {
        active: [5, 0, 5, 2],
        dividers: vec![],
        backgrounds: vec![],
    };
    let cursors = GridCursors {
        active: Some(active),
        active_position: Some([(6 * cw) as f32, ch as f32]),
        pane: Some(GridPane { focus: &focus }),
        ..Default::default()
    };
    let baseline = gpu.render(&cells, cols, cursors)?;
    let trail = Some(crate::cursor_animation::Trail {
        offset: [-3. * cw as f32, 0.],
        strength: 1.,
    });
    let pixels = gpu.render(&cells, cols, GridCursors { trail, ..cursors })?;
    let width = (u32::from(cols) * cw) as usize;
    let differences: Vec<_> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(baseline.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| (i % width, i / width))
        .collect();
    assert!(!differences.is_empty(), "did not paint any trail pixels");
    assert!(
        differences
            .iter()
            .all(|&(x, y)| (5 * cw as usize..6 * cw as usize).contains(&x) && y >= ch as usize),
        "trail changed the destination block or crossed the pane boundary"
    );
    let hidden = GridCursors {
        active: None,
        ..cursors
    };
    assert_eq!(
        gpu.render(&cells, cols, hidden)?,
        gpu.render(&cells, cols, GridCursors { trail, ..hidden })?
    );
    Ok(())
}

#[test]
fn animated_cursor_pixels() -> TestResult {
    let font = RuneFont::new(96, Some("Consolas"), 11., true)?;
    let mut gpu = Offscreen::with_adapter(font, true)?;
    let (cw, ch) = gpu.font.cell_size();
    let cols = 5;
    let width = u32::from(cols) * cw;
    let mut cells = vec![cell(""); 2 * usize::from(cols)];
    cells[1] = cell("█");
    let caret = Some((3, 1));
    let baseline = gpu.render(
        &cells,
        cols,
        GridCursors {
            caret,
            ..Default::default()
        },
    )?;
    let mut terminal = fixture_frame();
    terminal.cols = cols;
    terminal.rows = 2;
    let placement = GridPlacement {
        viewport: (width, 2 * ch),
        origin: (0, 0),
    };
    let pane_rect = [0, 0, cols, terminal.rows];
    let frame_interval = Duration::from_millis(16);
    let start = Instant::now();
    let target = |cursor| {
        Target::new(
            &CursorAnimation {
                pane: 1,
                cursor: Some(cursor),
                extra_cursors: Vec::new(),
                jump_trail: false,
                frame_interval,
            },
            &terminal,
            pane_rect,
            placement,
            (cw, ch),
        )
        .expect("cursor target in fixture")
    };
    let moved = start + frame_interval;
    let motion = |destination| {
        let old = Motion::default().sample(
            target(Cursor {
                col: 0,
                row: 0,
                ..destination
            }),
            start,
            frame_interval,
        );
        let target = target(destination);
        (old.sample(target.clone(), moved, frame_interval), target)
    };
    let background = Rgb { r: 220, g: 0, b: 0 };
    let foreground = Rgb { r: 0, g: 220, b: 0 };
    let border = Rgb { r: 0, g: 0, b: 220 };
    let pixel = |px: u32, py: u32| (py * width + px) as usize;
    let color = |rgb: Rgb| [rgb.r, rgb.g, rgb.b, 255];

    for shape in [
        CursorShape::Block,
        CursorShape::Beam,
        CursorShape::Underline,
    ] {
        let destination = Cursor {
            col: 3,
            row: 1,
            shape,
            blinking: false,
        };
        let (moving, target) = motion(destination);
        let sample = moving.sample(target.clone(), moved + frame_interval / 2, frame_interval);
        #[expect(clippy::cast_sign_loss, reason = "cursor coordinates are non-negative")]
        let [x, top] = sample
            .position()
            .expect("interpolated pixel position")
            .map(|v| v as u32);
        assert!((cw + 1..2 * cw - 1).contains(&x));
        assert!((1..ch - 2).contains(&top));
        let settled = sample.sample(target, moved + Duration::from_millis(40), frame_interval);
        assert_eq!(settled.position(), None);

        let cursors = GridCursors {
            active: Some(GridCursor {
                cursor: destination,
                foreground,
                background,
                border,
                focused: true,
            }),
            caret,
            ..Default::default()
        };
        let frame = gpu.render(
            &cells,
            cols,
            GridCursors {
                active_position: sample.position(),
                ..cursors
            },
        )?;
        let settled = gpu.render(
            &cells,
            cols,
            GridCursors {
                active_position: settled.position(),
                ..cursors
            },
        )?;
        let baseline = baseline.as_chunks::<4>().0;
        let frame = frame.as_chunks::<4>().0;
        let settled = settled.as_chunks::<4>().0;
        for y in 0..2 * ch {
            for col in 0..width {
                if (x..x + cw).contains(&col) && (top..top + ch).contains(&y) {
                    let i = pixel(col, y);
                    assert_eq!(
                        settled[i], baseline[i],
                        "{shape:?} left a mark at ({col}, {y})"
                    );
                    continue;
                }
                let i = pixel(col, y);
                assert_eq!(
                    frame[i], baseline[i],
                    "{shape:?} changed pixel ({col}, {y}) outside its interpolation bounds"
                );
            }
        }
        match shape {
            CursorShape::Block => {
                assert_eq!(frame[pixel(x, top)], color(border));
                assert_eq!(frame[pixel(2 * cw, top + 1)], color(background));
                assert!(
                    (top + 1..ch - 1).any(|y| (x + 1..2 * cw).any(|col| {
                        let i = pixel(col, y);
                        baseline[i] == color(FG) && frame[i] == color(foreground)
                    })),
                    "the stationary glyph should use the cursor foreground inside the moving block"
                );
            }
            CursorShape::Beam => {
                assert_eq!(frame[pixel(x, top + 1)], color(border));
                assert_eq!(
                    frame[pixel(x + 2, top + 1)],
                    baseline[pixel(x + 2, top + 1)]
                );
            }
            CursorShape::Underline => {
                assert_eq!(frame[pixel(2 * cw, top + ch - 1)], color(border));
                assert_eq!(
                    frame[pixel(2 * cw, top + ch - 3)],
                    baseline[pixel(2 * cw, top + ch - 3)]
                );
            }
        }
    }

    // Rasterized text must receive the interpolating block's foreground only
    // inside the block. A color glyph must retain its intrinsic ink.
    let destination = Cursor {
        col: 2,
        row: 0,
        shape: CursorShape::Block,
        blinking: false,
    };
    let (moving, target) = motion(destination);
    let sample = moving.sample(target, moved + 3 * frame_interval / 4, frame_interval);
    let position = sample
        .position()
        .expect("block crossing two stationary glyphs");
    #[expect(clippy::cast_sign_loss, reason = "cursor coordinates are non-negative")]
    let x = position[0] as u32;
    assert!((cw..2 * cw).contains(&x));
    let mut colored = vec![cell(""); 2 * usize::from(cols)];
    colored[1] = cell("A");
    colored[1].strikeout = true;
    colored[1].underline = Some(Underline {
        style: UnderlineStyle::Double,
        color: None,
    });
    colored[2] = cell("🙂");
    colored[2].wide = true;
    colored[3].wide_spacer = true;
    let baseline = gpu.render(&colored, cols, GridCursors::default())?;
    let painted = gpu.render(
        &colored,
        cols,
        GridCursors {
            active: Some(GridCursor {
                cursor: destination,
                foreground,
                background: BG,
                border,
                focused: true,
            }),
            active_position: Some(position),
            ..Default::default()
        },
    )?;
    let mask = gpu.render_over(
        &colored,
        cols,
        GridCursors::default(),
        rune_gpu::Color::TRANSPARENT,
    )?;
    let baseline = baseline.as_chunks::<4>().0;
    let painted = painted.as_chunks::<4>().0;
    let mask = mask.as_chunks::<4>().0;
    let mut antialiased = 0;
    let mut intrinsic = 0;
    let mut decorations = [false; 2];
    for y in 0..2 * ch {
        for col in 0..width {
            let i = pixel(col, y);
            let inside = (x..x + 2 * cw).contains(&col) && y < ch;
            let edge = col == x || col + 1 == x + 2 * cw || y == 0 || y + 1 == ch;
            let (expected, tolerance) = if inside && edge {
                (color(border), 0)
            } else if inside && col < 2 * cw {
                // Use the stationary glyph's coverage. Rune can rasterize a
                // different mask if the cell's original ink is changed.
                let a = u32::from(mask[i][3]);
                let partial = (1..255).contains(&a);
                antialiased += usize::from(partial);
                for (covered, row) in decorations.iter_mut().zip([ch / 2, ch - 3]) {
                    *covered |= y == row && a == 255;
                }
                let background = color(BG);
                let foreground = color(foreground);
                let expected = std::array::from_fn(|channel| {
                    let src = u32::from(foreground[channel]);
                    let dst = u32::from(background[channel]);
                    ((src * a + dst * (255 - a) + 127) / 255) as u8
                });
                // The mask readback quantizes coverage to one byte before blending.
                (expected, u8::from(partial))
            } else {
                let [r, g, b, _] = baseline[i];
                intrinsic += usize::from(inside && r > b && g > b);
                (baseline[i], 0)
            };
            assert!(
                painted[i]
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= tolerance),
                "cursor crossing text at ({col}, {y}): {:?} versus {expected:?}",
                painted[i]
            );
        }
    }
    assert!(
        antialiased > 0,
        "test must include partially covered text pixels"
    );
    assert!(intrinsic > 0, "test must include color emoji pixels");
    assert_eq!(
        decorations, [true; 2],
        "test must include strikeout and underline"
    );

    let focus = PaneFocus {
        active: [0, 0, 3, 1],
        dividers: vec![3],
        backgrounds: Vec::new(),
    };
    let pane = Some(GridPane { focus: &focus });
    cells[1].wide = true;
    cells[2].wide_spacer = true;
    let baseline = gpu.render(
        &cells,
        cols,
        GridCursors {
            pane,
            ..Default::default()
        },
    )?;
    let frame = gpu.render(
        &cells,
        cols,
        GridCursors {
            active: Some(GridCursor {
                cursor: Cursor {
                    col: 1,
                    row: 0,
                    shape: CursorShape::Block,
                    blinking: false,
                },
                foreground,
                background,
                border,
                focused: true,
            }),
            active_position: Some([(2 * cw + cw / 2) as f32, 0.]),
            pane,
            ..Default::default()
        },
    )?;
    let frame = frame.as_chunks::<4>().0;
    let baseline = baseline.as_chunks::<4>().0;
    assert_eq!(frame[pixel(3 * cw - 1, ch / 2)], color(background));
    for y in 0..ch {
        let first_outside = pixel(3 * cw, y);
        let row_end = pixel(width, y);
        assert_eq!(
            frame[first_outside..row_end],
            baseline[first_outside..row_end]
        );
    }
    let inactive = PaneFocus {
        active: [0; 4],
        ..focus
    };
    let pane = Some(GridPane { focus: &inactive });
    let dimmed = gpu.render(
        &cells,
        cols,
        GridCursors {
            pane,
            ..Default::default()
        },
    )?;
    let hollow = gpu.render(
        &cells,
        cols,
        GridCursors {
            active: Some(GridCursor {
                cursor: Cursor {
                    col: 1,
                    row: 0,
                    ..destination
                },
                foreground,
                background,
                border,
                focused: false,
            }),
            pane,
            ..Default::default()
        },
    )?;
    let dimmed = dimmed.as_chunks::<4>().0;
    let hollow = hollow.as_chunks::<4>().0;
    for y in 0..2 * ch {
        for col in 0..width {
            let outline = (cw..3 * cw).contains(&col)
                && y < ch
                && (col == cw || col + 1 == 3 * cw || y == 0 || y + 1 == ch);
            let i = pixel(col, y);
            assert_eq!(hollow[i], if outline { color(border) } else { dimmed[i] });
        }
    }
    Ok(())
}

#[test]
fn stationary_blink_reuses_only_submitted_pixels() -> TestResult {
    let mut gpu = Offscreen::with_adapter(RuneFont::new(96, Some("Consolas"), 11., true)?, true)?;
    let mut cells = vec![cell("A"); 16];
    cells[2].strikeout = true;
    let cursor = GridCursor {
        cursor: Cursor {
            col: 2,
            row: 0,
            shape: CursorShape::Block,
            blinking: true,
        },
        foreground: BG,
        background: FG,
        border: FG,
        focused: true,
    };
    let hidden = GridCursors {
        caret: Some((2, 0)),
        ..Default::default()
    };
    let visible = GridCursors {
        active: Some(cursor),
        ..hidden
    };
    let off = gpu.render(&cells, 8, hidden)?;
    let on = gpu.render(&cells, 8, visible)?;
    assert!(on != off);
    let seq = gpu.grid.upload_sequence();
    assert!(gpu.render(&cells, 8, hidden)? == off);
    assert!(gpu.render(&cells, 8, visible)? == on);
    assert_eq!(seq, gpu.grid.upload_sequence());

    let mut changed = cursor;
    changed.cursor.shape = CursorShape::Beam;
    let beam = GridCursors {
        active: Some(changed),
        ..hidden
    };
    assert!(gpu.render(&cells, 8, beam)? != on);
    let updated = gpu.grid.upload_sequence();
    assert_ne!(updated, seq);
    cells[7].text = "B".into();
    let edited = gpu.render(&cells, 8, hidden)?;
    assert!(edited != off);
    assert_ne!(updated, gpu.grid.upload_sequence());
    gpu.grid.clear_cache();
    assert!(gpu.render(&cells, 8, hidden)? == edited);

    // Preparing without submitting must not arm reuse.
    let (cw, ch) = gpu.font.cell_size();
    let place = GridPlacement {
        origin: (0, 0),
        viewport: (cw * 8, ch * 2),
    };
    gpu.grid
        .prepare(&mut gpu.font, &cells, 8, 2, place, visible)?;
    let pending = gpu.grid.upload_sequence();
    assert!(gpu.render(&cells, 8, hidden)? == edited);
    assert_ne!(pending, gpu.grid.upload_sequence());
    Ok(())
}

#[test]
fn edited_shared_viewport_cannot_replay_the_old_blink() -> TestResult {
    let mut gpu = Offscreen::with_adapter(RuneFont::new(96, Some("Consolas"), 11., true)?, true)?;
    let mut frame = crate::test_support::blank_frame(8, 2);
    frame.input_position = Some((1, 0));
    let cursor = Cursor {
        col: 1,
        row: 0,
        shape: CursorShape::Block,
        blinking: true,
    };
    let draw = |gpu: &mut Offscreen, f: &laztty_display::Frame| {
        gpu.render(&f.cells, f.cols, GridCursors::from_frame(f, true))
    };
    let initial = draw(&mut gpu, &frame)?;
    frame.cursor = Some(cursor);
    draw(&mut gpu, &frame)?;
    let seq = gpu.grid.upload_sequence();
    frame.cursor = None;
    assert!(draw(&mut gpu, &frame)? == initial);
    assert_eq!(gpu.grid.upload_sequence(), seq);
    frame.cells_mut()[3].text = "W".into();
    let edited = draw(&mut gpu, &frame)?;
    assert!(edited != initial);
    assert_ne!(gpu.grid.upload_sequence(), seq);
    gpu.grid.clear_cache();
    assert!(draw(&mut gpu, &frame)? == edited);
    Ok(())
}
