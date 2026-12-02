use super::*;
use laztty_core::{Cell, Modes, Rgb};
use std::time::Instant;
use windows::{
    Win32::UI::WindowsAndMessaging::*,
    core::{Interface, w},
};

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
            underline: false,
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
        title: String::new(),
        scroll_offset: 0,
        default_fg,
        default_bg,
        modes: Modes::default(),
    }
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
        let mut draws = Vec::new();
        for i in 0..110 {
            let start = Instant::now();
            renderer.draw_cells(&frame)?;
            let draw = start.elapsed();
            renderer.surface.present()?;
            if i >= 10 {
                draws.push(draw.as_micros());
                samples.push(start.elapsed().as_micros());
            }
        }
        samples.sort_unstable();
        draws.sort_unstable();
        println!(
            "Direct2D draw submission: p50 {} us p95 {} us",
            draws[49], draws[94]
        );
        println!(
            "{w}x{h}px cells, 120x36 grid, 100 draw + present API calls: p50 {} us p95 {} us",
            samples[49], samples[94]
        );
        // Read real GPU-produced BGRA, including the translucent clear and an explicit
        // background with exactly the same RGB as the transparent default.
        frame.cells[6].text.clear();
        frame.cells[7].text.clear();
        frame.cells[7].default_background = false;
        frame.cells[8].text = "\u{e0b0}".into();
        renderer.draw_cells(&frame)?;
        let target = &renderer.surface.target;
        let source: ID2D1Bitmap1 = target.GetTarget()?.cast()?;
        let readback = target.CreateBitmap(
            renderer.size,
            None,
            0,
            &D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: source.GetPixelFormat(),
                dpiX: 96.,
                dpiY: 96.,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            },
        )?;
        readback.CopyFromBitmap(None, &source, None)?;
        let map = readback.Map(D2D1_MAP_OPTIONS_READ)?;
        let alpha = |x: u32, y: u32| *map.bits.add((y * map.pitch + x * 4 + 3) as usize);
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
        readback.Unmap()?;
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}
