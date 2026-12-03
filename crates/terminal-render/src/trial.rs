use super::*;
use laztty_core::{Cell, CursorShape, Modes, Rgb};
use std::time::Instant;
use windows::{Win32::UI::WindowsAndMessaging::*, core::w};

#[test]
#[ignore = "requires a Windows composition device"]
fn focused_and_inactive_cursor_pixels() -> Result<()> {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("laztty cursor trial"),
            WS_POPUP,
            0,
            0,
            120,
            90,
            None,
            None,
            None,
            None,
        )?;
        let mut renderer = Renderer::new(hwnd.0 as isize, 96, 1., None, 12.)?;
        let (w, h) = renderer.cell_size();
        renderer.resize(w * 3, h, 96)?;
        let mut frame = fixture();
        frame.cols = 3;
        frame.rows = 1;
        frame.cells.truncate(3);
        frame.cells[0].text = "日".into();
        frame.cells[0].wide = true;
        frame.cells[1].text.clear();
        frame.cells[1].wide_spacer = true;
        frame.cells[2].text.clear();
        frame.cursor = Some(laztty_core::Cursor {
            col: 0,
            row: 0,
            shape: CursorShape::Block,
            blinking: false,
        });
        frame.cursor_fg = Rgb { r: 0, g: 255, b: 0 };
        frame.cursor_bg = Rgb { r: 255, g: 0, b: 0 };
        frame.cursor_border = Rgb { r: 0, g: 0, b: 255 };
        let last = (h - 1) * w * 3 + 2 * w - 1;
        for focused in [true, false] {
            renderer.draw_cells_with_cursor(&frame, focused)?;
            let pixels = crate::audit::read_pixels(&renderer)?;
            assert_eq!(pixels[0], [255, 0, 0, 255]);
            assert_eq!(pixels[last as usize], [255, 0, 0, 255]);
            assert_eq!(pixels.contains(&[0, 0, 255, 255]), focused);
            assert_eq!(pixels.iter().any(|p| p[1] > p[2] && p[1] > p[0]), focused);
            assert_eq!(pixels[(w * 3 - 1) as usize], [24, 24, 24, 255]);
        }
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}

pub(super) fn fixture() -> Frame {
    let default_bg = Rgb {
        r: 24,
        g: 24,
        b: 24,
    };
    let default_fg = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    let cells = (0..120 * 36)
        .map(|i| Cell {
            text: ["A", "/", "\\", "─", "日", ""][i % 6].into(),
            default_background: true,
            fg: default_fg,
            bg: default_bg,
            italic: false,
            bold: false,
            underline: None,
            strikeout: false,
            wide_spacer: i % 6 == 5,
            wide: i % 6 == 4,
        })
        .collect();
    Frame {
        cols: 120,
        rows: 36,
        cells,
        cursor: None,
        input_position: None,
        cursor_fg: default_bg,
        cursor_bg: default_fg,
        cursor_border: default_fg,
        selection: Vec::new(),
        title: String::new(),
        directory: None,
        scroll_offset: 0,
        default_fg,
        default_bg,
        modes: Modes::default(),
    }
}

#[test]
#[ignore = "requires a Windows composition device"]
fn sugarloaf_body_and_status_pixels() -> Result<()> {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("laztty grid readback"),
            WS_POPUP,
            0,
            0,
            360,
            120,
            None,
            None,
            None,
            None,
        )?;
        let mut renderer = Renderer::new(hwnd.0 as isize, 96, 0., Some("UDEV Gothic 35NFLG"), 11.)?;
        renderer.show_status_line(true);
        let (w, h) = renderer.cell_size();
        let (width, height) = (24 * w + 3, 5 * h + 7);
        renderer.resize(width, height, 96)?;
        let mut frame = fixture();
        frame.cols = 24;
        frame.rows = 4;
        frame.cells.truncate(96);
        let mut blank = frame.cells[0].clone();
        blank.text.clear();
        frame.cells.fill(blank.clone());
        frame.cells[0].text = "".into();
        frame.cells[0].fg = Rgb {
            r: 137,
            g: 180,
            b: 250,
        };
        frame.cells[2].text = "日".into();
        frame.cells[2].wide = true;
        frame.cells[3].wide_spacer = true;
        blank.bg = Rgb {
            r: 40,
            g: 80,
            b: 160,
        };
        blank.default_background = false;
        renderer.status_cells().unwrap().resize(24, blank.clone());
        let body_y = renderer.content_top();
        for bg in [
            Rgb {
                r: 180,
                g: 60,
                b: 30,
            },
            Rgb {
                r: 40,
                g: 155,
                b: 85,
            },
        ] {
            frame.cells[25].bg = bg;
            frame.cells[25].default_background = false;
            renderer.draw_cells(&frame)?;
            let pixels = crate::audit::read_pixels(&renderer)?;
            let at = |x, y| pixels[(width * y + x) as usize];
            assert_eq!(
                at(w, body_y + h),
                [bg.b, bg.g, bg.r, 255],
                "updated body background"
            );
            assert_eq!(
                at(width - 1, height - 1),
                [160, 80, 40, 255],
                "partial status column"
            );
            assert_eq!(at(width - 1, height - h - 1)[3], 0, "transparent gap");
            for (left, right) in [(0, w), (2 * w, 4 * w)] {
                assert!(
                    (body_y..body_y + h).any(|y| (left..right).any(|x| at(x, y)[3] > 0)),
                    "missing glyph"
                );
            }
        }
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires a Windows desktop and a composition device"]
fn render_trial() -> Result<()> {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("laztty render trial"),
            WS_POPUP,
            0,
            0,
            1200,
            720,
            None,
            None,
            None,
            None,
        )?;
        let mut renderer = Renderer::new(hwnd.0 as isize, 96, 0.4, None, 12.)?;
        println!("{}", renderer.adapter_info()?);
        let (w, h) = renderer.cell_size();
        renderer.resize(120 * w, 36 * h, 96)?;
        let mut frame = fixture();
        let mut samples = Vec::new();
        for i in 0..110 {
            let start = Instant::now();
            renderer.paint(&frame)?;
            if i >= 10 {
                samples.push(start.elapsed().as_micros());
            }
        }
        samples.sort_unstable();
        println!(
            "Sugarloaf/wgpu {w}x{h}px cells, 120x36, draw + present: p50 {} us, p95 {} us",
            samples[49], samples[94]
        );
        // Read real GPU-produced BGRA, including the translucent clear and an explicit
        // background with exactly the same RGB as the transparent default.
        frame.cells[6].text.clear();
        frame.cells[7].text.clear();
        frame.cells[7].default_background = false;
        frame.cells[8].text = "\u{e0b0}".into();
        renderer.draw_cells(&frame)?;
        let pixels = crate::audit::read_pixels(&renderer)?;
        let alpha = |x: u32, y: u32| pixels[(y * renderer.size.0 + x) as usize][3];
        assert!((101..=103).contains(&alpha(6 * w, 0)));
        assert_eq!(alpha(7 * w, 0), 255);
        for (x, span, s) in [
            (0, 1, "A"),
            (1, 1, "/"),
            (2, 1, "\\"),
            (3, 1, "─"),
            (4, 2, "日"),
            (8, 1, "Powerline"),
        ] {
            let ink = (0..h)
                .flat_map(|y| (x * w..(x + span) * w).map(move |col| (col, y)))
                .filter(|&(col, y)| alpha(col, y) > 104)
                .count();
            println!("{s}: {ink} ink pixels");
            assert!(ink > 0);
        }
        assert_eq!(alpha(8 * w, h / 2), 255);
        // Both diagonals must lean in the expected direction, including on Japanese Windows.
        for (col, rises_right) in [(1, true), (2, false)] {
            let mut weight = [0u32; 2];
            let mut x_sum = [0u32; 2];
            for y in 0..h {
                let half = (y >= h / 2) as usize;
                for x in 0..w {
                    let ink = alpha(col * w + x, y).saturating_sub(103) as u32;
                    weight[half] += ink;
                    x_sum[half] += x * ink;
                }
            }
            assert!(weight.iter().all(|v| *v > 0));
            assert_eq!(
                x_sum[0] as u64 * weight[1] as u64 > x_sum[1] as u64 * weight[0] as u64,
                rises_right
            );
        }
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}
