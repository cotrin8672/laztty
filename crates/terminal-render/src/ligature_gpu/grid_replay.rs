//! Replay identical grid inputs across builds. See docs/quality.md.
use super::*;
use crate::rune_grid::GridCursor;
use laztty_display::RowDelta;
use laztty_display::{Cursor, CursorShape};
use std::sync::Arc;

#[test]
fn profile_grid() {
    let (device, queue, info) =
        crate::test_support::dx12_device(rune_gpu::PowerPreference::HighPerformance, false)
            .unwrap();
    println!("ADAPTER {:?}", info.name);
    let mut grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    grid.isolate_comparison_fonts(&font);
    let (cw, ch) = font.cell_size();
    for (w, h) in [(120u16, 36u16), (240, 80)] {
        let cells: Vec<_> = (0..w as usize * h as usize)
            .map(|i| cell(&((65 + (i + i / w as usize) % 26) as u8 as char).to_string()))
            .collect();
        let fg = cells[0].fg;
        let bg = cells[0].bg;
        let curs = |on: bool| GridCursors {
            caret: Some((4, 2)),
            active: on.then_some(GridCursor {
                cursor: Cursor {
                    col: 4,
                    row: 2,
                    shape: CursorShape::Block,
                    blinking: true,
                },
                background: bg,
                foreground: fg,
                border: fg,
                focused: true,
            }),
            ..Default::default()
        };
        let p = GridPlacement {
            viewport: (w as u32 * cw, h as u32 * ch),
            origin: (0, 0),
        };
        let (width, height) = p.viewport;
        let clear = rune_gpu::Color::BLACK;
        let texture = target(&device, width, height);
        let view = texture.create_view(&Default::default());
        for mode in [
            "still", "blink", "type", "move", "caret", "scroll", "theme", "cjk", "emoji",
        ] {
            let mut cells = cells.clone();

            if mode == "cjk" || mode == "emoji" {
                for r in 0..h as usize {
                    let i = r * w as usize;
                    cells[i] = cell(if mode == "cjk" { "日" } else { "🚀" });
                    cells[i].wide = true;
                    cells[i + 1] = cell("");
                    cells[i + 1].wide_spacer = true;
                }
            }

            let mut frame = crate::test_support::blank_frame(w, h);
            frame.cells = Arc::new(cells.clone());
            let times =
                std::env::var("LAZTTY_GRID_SAMPLES").map_or(2, |n| n.parse::<i32>().unwrap());
            assert!(times > 0);
            let mut samples = Vec::new();
            for i in -6i32..times {
                let k = i.rem_euclid(10);
                if mode == "type" {
                    cells[12] = cell(if k % 2 == 0 { "Q" } else { "Z" });
                }
                if mode == "scroll" {
                    cells.rotate_left(w as usize);
                }
                if mode == "theme" {
                    for cell in &mut cells {
                        cell.fg.r = if k % 2 == 0 { 188 } else { 189 };
                    }
                }
                let mut place = p;
                if mode == "move" {
                    place.origin.1 = -k;
                }
                let mut cs = curs(mode != "blink" || k % 2 == 0);
                if mode == "caret" {
                    let col = u16::try_from(k).unwrap() + 2;
                    cs.caret = Some((col, 2));
                    cs.active.as_mut().unwrap().cursor.col = col;
                }
                // Model decoded frames. Allocate outside the measured render interval.
                if matches!(mode, "type" | "scroll" | "theme") {
                    let next = Arc::new(cells.clone());
                    frame.row_delta = match mode {
                        "type" => Some(Arc::new(RowDelta::from_patch(
                            &frame.cells,
                            &next,
                            (w, h),
                            0,
                            &[0],
                        ))),
                        "scroll" => Some(Arc::new(RowDelta::from_patch(
                            &frame.cells,
                            &next,
                            (w, h),
                            1,
                            &[h - 1],
                        ))),
                        _ => None,
                    };
                    frame.cells = next;
                }
                cs.frame = Some(&frame);
                let t = std::time::Instant::now();
                grid.prepare(&mut font, &frame.cells, w, h, place, cs)
                    .unwrap();
                let cpu = t.elapsed().as_nanos();
                {
                    let encoder = encode(&device, &mut grid, &view, clear);
                    queue.submit([encoder.finish()]);
                    grid.grid_submitted();
                }
                let sent = t.elapsed().as_nanos();
                {
                    device
                        .poll(rune_gpu::PollType::wait_indefinitely())
                        .unwrap();
                }
                let end = t.elapsed().as_nanos();
                if i >= 0 {
                    samples.push((i, cpu, sent, end));
                }
            }
            for (i, cpu, sent, end) in samples {
                println!("BENCH {w} {mode} {i} {cpu} {sent} {end}");
            }
        }
    }
}
#[test]
fn profile_pixels() -> TestResult {
    let mut gpu = Offscreen::with_adapter(
        RuneFont::new(96, Some("Consolas"), 11., true)?,
        std::env::var_os("LAZTTY_GRID_WARP").is_some(),
    )?;
    let mut cells: Vec<_> = (0..48 * 8)
        .map(|i| {
            cell(if i % 7 == 0 {
                "="
            } else if i % 7 == 1 {
                ">"
            } else {
                "K"
            })
        })
        .collect();
    let mut frame = crate::test_support::blank_frame(48, 8);
    frame.cells = Arc::new(cells.clone());
    let mut out = Vec::<u8>::new();
    for i in 0u16..64 {
        if i == 8 {
            cells[102].text = "日".into();
            cells[102].wide = true;
            cells[103].text = "".into();
            cells[103].wide_spacer = true;
        }
        if i == 16 {
            cells[104].text = "🚀".into();
            cells[104].wide = true;
            cells[105].text = "".into();
            cells[105].wide_spacer = true;
        }
        if i == 24 {
            cells[106].text = "e\u{301}".into();
            cells[107].strikeout = true;
            cells[107].default_background = false;
            cells[107].bg = FG;
        }
        if i == 32 {
            cells.rotate_left(48);
        }
        if i == 40 {
            cells[0].bold = true;
            cells[0].italic = true;
        }
        if i == 48 {
            gpu.grid.clear_cache();
        }
        let col = if i < 8 {
            5
        } else if i < 24 {
            if i < 16 { 6 } else { 8 }
        } else {
            i / 2 % 16
        };
        let shape = match i / 8 {
            4 => CursorShape::Beam,
            5 => CursorShape::Underline,
            _ => CursorShape::Block,
        };
        let cursor = GridCursor {
            cursor: Cursor {
                col,
                row: 2,
                shape,
                blinking: true,
            },
            foreground: BG,
            background: FG,
            border: FG,
            focused: !(48..56).contains(&i),
        };
        let selected = 99..=110;
        if matches!(i, 8 | 16 | 24 | 32 | 40) {
            let next = Arc::new(cells.clone());
            let (shift, row) = match i {
                32 => (1, 7),
                40 => (0, 0),
                _ => (0, 2),
            };
            frame.row_delta = Some(Arc::new(RowDelta::from_patch(
                &frame.cells,
                &next,
                (48, 8),
                shift,
                &[row],
            )));
            frame.cells = next;
        }
        let cs = GridCursors {
            frame: Some(&frame),
            active: (i % 2 == 0).then_some(cursor),
            caret: Some((col, 2)),
            selection: if i >= 56 {
                std::slice::from_ref(&selected)
            } else {
                &[]
            },
            ..Default::default()
        };
        let pixels = gpu.render(&frame.cells, 48, cs)?;
        out.extend(pixels);
    }
    let size = out.len() / 64;
    assert!(size > 0);
    for pair in out.chunks_exact(size * 2) {
        assert!(pair[..size] != pair[size..], "blink did not change pixels");
    }
    if let Some(path) = std::env::var_os("LAZTTY_GRID_RGBA") {
        std::fs::write(path, out)?;
    }
    Ok(())
}
