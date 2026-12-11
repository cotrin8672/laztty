use super::*;
use laztty_core::{Cell, CursorShape, Modes, Rgb};
use std::sync::Arc;
use std::time::Instant;
use windows::{
    Win32::UI::WindowsAndMessaging::*,
    core::{PCWSTR, w},
};

pub(super) struct HiddenWindow(pub(super) HWND);

impl HiddenWindow {
    pub(super) fn new(title: PCWSTR) -> Result<Self> {
        // SAFETY: `title` is a valid null-terminated UTF-16 string and creates a hidden test window.
        Ok(Self(unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                title,
                WS_POPUP,
                0,
                0,
                160,
                160,
                None,
                None,
                None,
                None,
            )?
        }))
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned HWND created in `HiddenWindow::new` and destroyed once on drop.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[test]
#[ignore = "offscreen GPU readback; requires the installed UDEV audit font"]
fn powerline_diagonals_reach_cell_edges_without_leaking() -> Result<()> {
    let window = HiddenWindow::new(w!("Powerline diagonal regression"))?;
    assert!(
        // SAFETY: `window.0` is a live HWND owned by `HiddenWindow`.
        !unsafe { IsWindowVisible(window.0) }.as_bool()
    );
    let background = [0, 0, 0, 255];
    for dpi in [96, 144] {
        // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
        let mut renderer = unsafe {
            Renderer::new(
                window.0.0 as isize,
                dpi,
                1.,
                Some("UDEV Gothic 35NFLG"),
                11.,
            )?
        };
        renderer.set_synthetic_bold(true);
        let (cw, ch) = renderer.cell_size();
        let width = 5 * cw;
        renderer.resize(width, ch, dpi)?;
        let mut frame = fixture();
        frame.cols = 5;
        frame.rows = 1;
        frame.default_bg = Rgb { r: 0, g: 0, b: 0 };
        let mut blank = frame.cells[0].clone();
        blank.text.clear();
        blank.bg = frame.default_bg;
        frame.cells = Arc::new(vec![blank; 5]);
        for cell in &mut frame.cells_mut()[..3] {
            cell.text = "\u{e0b9}".into();
        }
        frame.cells_mut()[3].text = "A".into();
        let mut regular = Vec::new();
        for bold in [false, true] {
            for cell in frame.cells_mut() {
                cell.bold = bold;
            }
            renderer.draw_cells(&frame)?;
            let pixels = crate::audit::read_pixels(&renderer)?;
            for y in [0, ch - 1] {
                assert!(
                    (0..cw).any(|x| pixels[(y * width + x) as usize] != background),
                    "diagonal stopped short of the cell edge at row {y}"
                );
            }
            for y in 0..ch {
                for x in 0..cw {
                    let first = pixels[(y * width + x) as usize];
                    for col in 1..3 {
                        assert_eq!(
                            first,
                            pixels[(y * width + col * cw + x) as usize],
                            "adjacent diagonals have different shapes"
                        );
                    }
                    if bold {
                        assert_eq!(first, regular[(y * cw + x) as usize]);
                    } else {
                        regular.push(first);
                    }
                    assert_eq!(
                        pixels[(y * width + 4 * cw + x) as usize],
                        background,
                        "diagonal leaked into blank cell"
                    );
                }
            }
        }
        assert!(
            // SAFETY: `window.0` is a live HWND owned by `HiddenWindow`.
            !unsafe { IsWindowVisible(window.0) }.as_bool()
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a Windows composition device"]
fn focused_and_inactive_cursor_pixels() -> Result<()> {
    // SAFETY: Creates a hidden test window with valid UTF-16 literals and destroys it before returning.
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
        let cells = frame.cells_mut();
        cells.truncate(3);
        cells[0].text = "日".into();
        cells[0].wide = true;
        cells[1].text.clear();
        cells[1].wide_spacer = true;
        cells[2].text.clear();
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

#[test]
#[ignore = "offscreen GPU readback; requires the installed UDEV audit font"]
fn split_pane_cursor_pixels() -> Result<()> {
    let window = HiddenWindow::new(w!("laztty pane GPU fixture"))?;
    assert!(
        // SAFETY: `window.0` is a live HWND owned by `HiddenWindow`.
        !unsafe { IsWindowVisible(window.0) }.as_bool()
    );
    // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
    let mut renderer =
        unsafe { Renderer::new(window.0.0 as isize, 96, 1., Some("UDEV Gothic 35NFLG"), 11.)? };
    let (cw, ch) = renderer.cell_size();
    let (cols, rows) = (11u16, 7u16);
    let (width, height) = (u32::from(cols) * cw, u32::from(rows) * ch);
    renderer.resize(width, height, 96)?;
    let mut frame = fixture();
    frame.cols = cols;
    frame.rows = rows;
    let rgb = |r, g, b| Rgb { r, g, b };
    let pane_colors = [
        rgb(32, 52, 80),
        rgb(65, 39, 70),
        rgb(27, 68, 40),
        rgb(71, 50, 25),
    ];
    let mut blank = frame.cells[0].clone();
    blank.text.clear();
    blank.default_background = false;
    let mut cells = vec![blank; usize::from(cols) * usize::from(rows)];
    for y in 0..rows {
        for x in 0..cols {
            let cell = &mut cells[usize::from(y * cols + x)];
            cell.bg = pane_colors[usize::from(x > 5) + 2 * usize::from(y > 3)];
            if x == 5 || y == 3 {
                cell.text = match (x == 5, y == 3) {
                    (true, true) => "┼",
                    (true, false) => "│",
                    _ => "─",
                }
                .into();
                cell.bg = frame.default_bg;
                cell.fg = rgb(190, 190, 210);
            }
        }
    }
    for (x, y, text) in [(1, 0, "L"), (7, 0, "R"), (1, 4, "B"), (7, 4, "C")] {
        cells[y * usize::from(cols) + x].text = text.into();
    }
    let cursor = |col, row| Cursor {
        col,
        row,
        shape: CursorShape::Block,
        blinking: false,
    };
    frame.cursor = Some(cursor(2, 1));
    frame.cursor_fg = rgb(240, 240, 20);
    frame.cursor_bg = rgb(220, 30, 40);
    frame.cursor_border = rgb(20, 220, 230);
    cells[usize::from(5 * cols + 1)].text = "日".into();
    cells[usize::from(5 * cols + 1)].wide = true;
    cells[usize::from(5 * cols + 2)].wide_spacer = true;
    frame.cells = Arc::new(cells);
    let inactive = [
        (cursor(8, 1), rgb(160, 100, 240)),
        (cursor(1, 5), rgb(240, 180, 40)),
    ];
    let bgra = |c: Rgb| [c.b, c.g, c.r, 255];
    for focused in [true, false] {
        renderer.draw_cells_with_cursor(&frame, focused)?;
        let view = renderer
            .last_texture
            .as_ref()
            .unwrap()
            .create_view(&Default::default());
        renderer.render_with_cursors(
            &frame,
            focused,
            &view,
            None,
            FrameOverlays {
                inactive: &inactive,
                ..Default::default()
            },
        )?;
        let pixels = crate::audit::read_pixels(&renderer)?;
        let at = |x, y| pixels[(y * width + x) as usize];
        for (x, y, color) in [
            (0, 0, pane_colors[0]),
            (6, 0, pane_colors[1]),
            (0, 6, pane_colors[2]),
            (6, 6, pane_colors[3]),
        ] {
            assert_eq!(at(x * cw, y * ch), bgra(color), "distinct pane backgrounds");
        }
        let divider = bgra(rgb(190, 190, 210));
        let divider_x = (5 * cw..6 * cw)
            .find(|&x| at(x, ch / 2) == divider)
            .expect("vertical stroke");
        let divider_y = (3 * ch..4 * ch)
            .find(|&y| at(cw / 2, y) == divider)
            .expect("horizontal stroke");
        assert!(
            (0..height).all(|y| at(divider_x, y) == divider),
            "vertical divider joins across every cell edge"
        );
        assert!(
            (0..width).all(|x| at(x, divider_y) == divider),
            "horizontal divider joins across every cell edge"
        );
        assert_eq!(
            at(2 * cw, ch),
            bgra(frame.cursor_border),
            "active cursor border"
        );
        assert_eq!(
            at(2 * cw + cw / 2, ch + ch / 2),
            bgra(if focused {
                frame.cursor_bg
            } else {
                pane_colors[0]
            }),
            "focused block becomes an outline on blur"
        );
        assert_eq!(at(8 * cw, ch), bgra(inactive[0].1), "inactive border");
        assert_eq!(
            at(8 * cw + cw / 2, ch + ch / 2),
            bgra(pane_colors[1]),
            "inactive interior remains unfilled"
        );
        assert_eq!(
            at(3 * cw - 1, 6 * ch - 1),
            bgra(inactive[1].1),
            "wide inactive outline spans both cells"
        );
        assert!(
            pixels.contains(&[255, 255, 255, 255]),
            "pane glyphs remain visible"
        );
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/measurements/panes");
        std::fs::create_dir_all(&directory).unwrap();
        let rgba = pixels
            .into_iter()
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect();
        image::RgbaImage::from_raw(width, height, rgba)
            .unwrap()
            .save(directory.join(format!("gpu-panes-focused-{focused}.png")))
            .unwrap();
        assert!(
            // SAFETY: `window.0` is a live HWND owned by `HiddenWindow`.
            !unsafe { IsWindowVisible(window.0) }.as_bool()
        );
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
        cells: Arc::new(cells),
        cursor: None,
        extra_cursors: Vec::new(),
        input_position: None,
        cursor_fg: default_bg,
        cursor_bg: default_fg,
        cursor_border: default_fg,
        selection: Vec::new(),
        title: String::new(),
        user_vars: Default::default(),
        progress: None,
        directory: None,
        scroll_offset: 0,
        scroll_fraction: 0.,
        preceding: None,
        default_fg,
        default_bg,
        modes: Modes::default(),
        inline_anchor: None,
        webviews: Vec::new(),
        sized_text: Vec::new(),
        images: Vec::new(),
        next_image_frame: None,
    }
}

#[test]
#[ignore = "requires a Windows composition device"]
fn rune_body_and_status_pixels() -> Result<()> {
    // SAFETY: Creates a hidden test window with valid UTF-16 literals and destroys it before returning.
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
        let cells = frame.cells_mut();
        cells.truncate(96);
        let mut blank = cells[0].clone();
        blank.text.clear();
        cells.fill(blank.clone());
        cells[0].text = "".into();
        cells[0].fg = Rgb {
            r: 137,
            g: 180,
            b: 250,
        };
        cells[2].text = "日".into();
        cells[2].wide = true;
        cells[3].wide_spacer = true;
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
            frame.cells_mut()[25].bg = bg;
            frame.cells_mut()[25].default_background = false;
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
#[ignore = "requires a Windows composition device and DX12 readback"]
fn layered_default_and_explicit_background_pixels() -> Result<()> {
    // SAFETY: Creates a hidden test window with valid UTF-16 literals and destroys it before returning.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("laztty layered readback"),
            WS_POPUP,
            0,
            0,
            160,
            90,
            None,
            None,
            None,
            None,
        )?;
        let mut renderer = Renderer::new(hwnd.0 as isize, 96, 0.5, None, 12.)?;
        let (cw, ch) = renderer.cell_size();
        renderer.resize(4 * cw, 2 * ch, 96)?;
        let overlay = renderer.add_terminal_webview()?;
        let gray = |value| Rgb {
            r: value,
            g: value,
            b: value,
        };
        renderer.set_pane_focus(Some(PaneFocus {
            active: [0, 0, 2, 1],
            dividers: vec![2],
            backgrounds: vec![
                PaneBackground {
                    rect: [0, 0, 2, 1],
                    color: gray(80),
                },
                PaneBackground {
                    rect: [3, 0, 1, 1],
                    color: gray(200),
                },
            ],
        }));
        let mut frame = fixture();
        frame.cols = 4;
        frame.rows = 1;
        frame.default_bg = gray(80);
        let default_bg = frame.default_bg;
        let cells = frame.cells_mut();
        cells.truncate(4);
        for cell in &mut *cells {
            cell.text.clear();
            cell.default_background = true;
            cell.bg = default_bg;
        }
        cells[1].default_background = false;
        cells[3].bg = gray(200);
        let divider_color = Rgb {
            r: 31,
            g: 167,
            b: 225,
        };
        cells[2].text.push('│');
        cells[2].fg = divider_color;
        let background = renderer.readback_texture();
        let foreground = renderer.readback_texture();
        renderer.render_with_cursors(
            &frame,
            true,
            &foreground.create_view(&Default::default()),
            Some(&background.create_view(&Default::default())),
            FrameOverlays::default(),
        )?;
        renderer.last_texture = Some(foreground);
        let pixels = crate::audit::read_pixels(&renderer)?;
        assert_eq!(pixels[0], [0; 4]);
        assert_eq!(pixels[cw as usize], [80, 80, 80, 255]);
        assert_eq!(pixels[(3 * cw) as usize], [0; 4]);
        let steady_stroke = pixels[(2 * cw) as usize..(3 * cw) as usize].to_vec();
        assert!(steady_stroke.iter().any(|pixel| pixel[3] == 255));
        renderer.last_texture = Some(background);
        let pixels = crate::audit::read_pixels(&renderer)?;
        let active = pixels[0];
        assert_eq!(active[..3], [40, 40, 40]);
        assert!((127..=128).contains(&active[3]));
        assert_eq!(pixels[(2 * cw) as usize], active);
        let inactive = pixels[(3 * cw) as usize];
        assert_eq!(inactive[3], active[3]);
        assert_eq!(inactive[0], inactive[1]);
        assert_eq!(inactive[1], inactive[2]);
        assert!((88..=93).contains(&inactive[0]));

        // Move the separator into the middle of a cell. Replacement must preserve alpha,
        // match the steady inactive tint, and leave the row below the pane untouched.
        let left = 2 * cw - 3;
        let right = left + cw;
        let split = SplitLayers {
            panes: &[],
            backgrounds: &[
                PositionedBackground {
                    clip: [0, 0, left, ch],
                    color: gray(80),
                    active: true,
                },
                PositionedBackground {
                    clip: [left, 0, cw, ch],
                    color: gray(80),
                    active: true,
                },
                PositionedBackground {
                    clip: [right, 0, 4 * cw - right, ch],
                    color: gray(200),
                    active: false,
                },
            ],
            dividers: &[PositionedDivider {
                origin: (left as i32, 0),
                clip: [left, 0, cw, ch],
                vertical: true,
                color: divider_color,
            }],
            fading: None,
        };
        frame.cells_mut()[2].text.clear();
        let background = renderer.readback_texture();
        let foreground = renderer.readback_texture();
        renderer.render_with_cursors(
            &frame,
            true,
            &foreground.create_view(&Default::default()),
            Some(&background.create_view(&Default::default())),
            FrameOverlays {
                split,
                ..FrameOverlays::default()
            },
        )?;
        renderer.last_texture = Some(background);
        let moving = crate::audit::read_pixels(&renderer)?;
        assert_eq!(moving[left as usize - 1], active);
        assert_eq!(moving[right as usize], inactive);
        for (&stroke, &pixel) in steady_stroke
            .iter()
            .zip(&moving[left as usize..right as usize])
        {
            assert_eq!(pixel, if stroke[3] == 255 { stroke } else { active });
        }
        assert_eq!(moving[(4 * cw * ch + right) as usize], active);

        assert!(renderer.paint_with_scroll(&frame, true, &[], &[])?);
        overlay.visual().SetOffsetY2(3.)?;
        overlay.mark_changed();
        assert!(renderer.paint_with_scroll(&frame, true, &[], &[])?);
        assert!(!renderer.composition_pending());
        renderer.resize(5 * cw, ch, 96)?;
        assert!(renderer.paint_with_scroll(&frame, true, &[], &[])?);

        drop(overlay);
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires a Windows desktop and a composition device"]
fn render_trial() -> Result<()> {
    // SAFETY: Creates a test window with valid UTF-16 literals and destroys it before returning.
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
            "Rune/wgpu {w}x{h}px cells, 120x36, draw + present: p50 {} us, p95 {} us",
            samples[49], samples[94]
        );
        // Read real GPU-produced BGRA, including the translucent clear and an explicit
        // background with exactly the same RGB as the transparent default.
        let cells = frame.cells_mut();
        cells[6].text.clear();
        cells[7].text.clear();
        cells[7].default_background = false;
        cells[8].text = "\u{e0b0}".into();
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
