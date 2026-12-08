use super::{FG, GlyphRasterizer, Offscreen, TestResult, cell};
use crate::{
    PaneFocus,
    sugar_grid::{GridCursor, GridCursors, GridPane},
};
use laztty_core::{Cursor, CursorShape, Rgb};

#[test]
fn animated_cursor_pixels() -> TestResult {
    let raster = GlyphRasterizer::new(96, Some("Consolas"), 11., true)?;
    let mut gpu = Offscreen::with_adapter(raster, true)?;
    let (cw, ch) = gpu.raster.cell_size();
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
    let x = cw + cw / 2;
    let top = ch / 2;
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
        let cursors = GridCursors {
            active: Some(GridCursor {
                cursor: Cursor {
                    col: 3,
                    row: 1,
                    shape,
                    blinking: false,
                },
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
                active_position: Some([x as f32, top as f32]),
                ..cursors
            },
        )?;
        let settled = gpu.render(&cells, cols, cursors)?;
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

    let focus = PaneFocus {
        active: [0, 0, 3, 1],
        dividers: vec![3],
        backgrounds: Vec::new(),
    };
    let pane = Some(GridPane {
        focus: &focus,
        opacity: 1.,
    });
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
    Ok(())
}
