use super::{BG, TestResult, cell};
use crate::{
    PaneBackground, PaneFocus, Renderer,
    audit::read_pixels,
    trial::{HiddenWindow, fixture},
};
use laztty_core::{Frame, Rgb};
use std::{path::Path, sync::Arc};
use windows::{Win32::UI::WindowsAndMessaging::IsWindowVisible, core::w};

fn render(renderer: &mut Renderer, frame: &Frame) -> TestResult<Vec<u8>> {
    renderer.draw_cells(frame)?;
    Ok(read_pixels(renderer)?
        .into_iter()
        .flat_map(|[b, g, r, a]| [r, g, b, a])
        .collect())
}

#[test]
#[ignore = "DX12 composition readback; requires installed UDEV Gothic 35NFLG"]
fn inactive_pane_hsb_focus_and_alpha_gpu() -> TestResult {
    // Independent HSV reference: the production shader uses the reduced
    // fixed-hue formula, while this follows the upstream RGB/HSV conversion.
    let reference = |color: [f64; 3]| {
        let c = color.map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        let max = c.into_iter().fold(0_f64, f64::max);
        let min = c.into_iter().fold(1_f64, f64::min);
        let d = max - min;
        let hue = if d == 0. {
            0.
        } else if max == c[0] {
            ((c[1] - c[2]) / d).rem_euclid(6.)
        } else if max == c[1] {
            (c[2] - c[0]) / d + 2.
        } else {
            (c[0] - c[1]) / d + 4.
        };
        let value = max * 0.8;
        let saturation = if max == 0. { 0. } else { d / max * 0.9 };
        let chroma = value * saturation;
        let x = chroma * (1. - (hue.rem_euclid(2.) - 1.).abs());
        let rgb = match hue as u8 {
            0 => [chroma, x, 0.],
            1 => [x, chroma, 0.],
            2 => [0., chroma, x],
            3 => [0., x, chroma],
            4 => [x, 0., chroma],
            _ => [chroma, 0., x],
        };
        rgb.map(|v| {
            let v = v + value - chroma;
            if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            }
        })
    };

    let cols = 12_u16;
    let mut blank = cell("");
    blank.bg = BG;
    let mut cells = vec![blank.clone(); usize::from(cols) * 3];
    let dividers = vec![5, 17, 29];
    for &index in &dividers {
        cells[index].text = "│".into();
    }
    for origin in [0, 6] {
        cells[12 + origin + 1].text = "A".into();
        cells[12 + origin + 2].text = "🙂".into();
        cells[12 + origin + 2].wide = true;
        cells[12 + origin + 3].wide_spacer = true;
        cells[24 + origin + 1].bg = Rgb {
            r: 180,
            g: 60,
            b: 30,
        };
        cells[24 + origin + 1].default_background = false;
    }
    let [left, right] = [[0, 0, 5, 3], [6, 0, 6, 3]].map(|active| PaneFocus {
        active,
        dividers: dividers.clone(),
        backgrounds: [[0, 0, 5, 3], [6, 0, 6, 3]]
            .map(|rect| PaneBackground { rect, color: BG })
            .to_vec(),
    });
    let window = HiddenWindow::new(w!("laztty pane focus readback"))?;
    let family = Some("UDEV Gothic 35NFLG");
    // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, 96, 1., family, 11.)? };
    renderer.set_synthetic_bold(true);
    let (cw, ch) = renderer.cell_size();
    let (width, height) = (u32::from(cols) * cw, 3 * ch);
    renderer.resize(width, height, 96)?;
    let mut frame = fixture();
    frame.cols = cols;
    frame.rows = 3;
    frame.cells = Arc::new(cells);
    frame.default_bg = BG;
    let footer = Frame {
        cells: Arc::new(vec![cell("F"); usize::from(cols)]),
        rows: 1,
        ..frame.clone()
    };
    let footer_before = render(&mut renderer, &footer)?;
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/measurements/inactive-panes");
    std::fs::create_dir_all(&directory)?;
    let at = |pixels: &[u8], x: u32, y: u32| -> [u8; 4] {
        pixels[((y * width + x) * 4) as usize..((y * width + x) * 4 + 4) as usize]
            .try_into()
            .unwrap()
    };
    let close = |actual: [u8; 4], rgb: [f64; 3], alpha: f64| {
        for (a, expected) in actual.into_iter().zip(
            rgb.map(|v| (v * alpha * 255.).round())
                .into_iter()
                .chain([(alpha * 255.).round()]),
        ) {
            assert!(
                (f64::from(a) - expected).abs() <= 1.,
                "{actual:?} versus {rgb:?} alpha={alpha}"
            );
        }
    };
    for opacity in [0., 0.7, 1.] {
        renderer.reconfigure(96, opacity, family, 11.)?;
        renderer.set_pane_focus(Some(left.clone()));
        let before = render(&mut renderer, &frame)?;
        let cache = renderer.body.cache_state();
        renderer.set_pane_focus(Some(right.clone()));
        let after = render(&mut renderer, &frame)?;
        assert_eq!(
            cache,
            renderer.body.cache_state(),
            "focus swap must reuse glyph/atlas cache"
        );
        for (i, (a, b)) in before
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.as_chunks::<4>().0)
            .enumerate()
        {
            assert_eq!(
                a[3],
                b[3],
                "HSB must preserve alpha at ({}, {}) with opacity {opacity}: {a:?} versus {b:?}",
                i as u32 % width,
                i as u32 / width,
            );
        }
        let bg = [BG.r, BG.g, BG.b].map(|v| f64::from(v) / 255.);
        close(at(&before, 0, 0), bg, f64::from(opacity));
        close(at(&before, 6 * cw, 0), reference(bg), f64::from(opacity));
        close(at(&after, 0, 0), reference(bg), f64::from(opacity));
        close(at(&after, 6 * cw, 0), bg, f64::from(opacity));
        close(
            at(&before, 7 * cw, 2 * ch),
            reference([180., 60., 30.].map(|v| v / 255.)),
            1.,
        );
        for y in 0..height {
            for x in 5 * cw..6 * cw {
                assert_eq!(
                    at(&before, x, y),
                    at(&after, x, y),
                    "divider changed on focus"
                );
            }
        }
        if opacity == 0. {
            let yellow = (ch..2 * ch).any(|y| {
                (2 * cw..4 * cw).any(|x| {
                    let [r, g, b, a] = at(&before, x, y);
                    a >= 192 && r > b && g > b
                })
            });
            assert!(
                yellow,
                "color emoji must retain its yellow ink instead of the blue cell foreground"
            );
            for (start, end) in [(cw, 2 * cw), (2 * cw, 4 * cw)] {
                let mut checked = 0;
                for y in ch..2 * ch {
                    for x in start..end {
                        let a = at(&before, x, y);
                        let b = at(&after, x, y);
                        if a[3] < 192 {
                            continue;
                        }
                        let alpha = f64::from(a[3]) / 255.;
                        let rgb =
                            reference([a[0], a[1], a[2]].map(|v| f64::from(v) / 255. / alpha));
                        for channel in 0..3 {
                            assert!(
                                (f64::from(b[channel]) - rgb[channel] * alpha * 255.).abs() <= 3.
                            );
                        }
                        checked += 1;
                    }
                }
                assert!(
                    checked > 10,
                    "monochrome and color-atlas glyph coverage must be tested"
                );
            }
        }
        for (name, pixels) in [("left", before), ("right", after)] {
            image::RgbaImage::from_raw(width, height, pixels)
                .unwrap()
                .save(directory.join(format!("focus-{name}-opacity-{opacity}.png")))?;
        }
    }
    renderer.set_pane_focus(None);
    assert_eq!(
        footer_before,
        render(&mut renderer, &footer)?,
        "footer/no-pane rendering must stay unchanged"
    );
    std::fs::write(
        directory.join("result.json"),
        "{\"passed\":true,\"opacity_cases\":[0,0.7,1],\"focus_swaps\":3,\"alpha_preserved\":true,\"glyph_cache_reused\":true,\"color_atlas_checked\":true,\"footer_unchanged\":true,\"hidden_hwnd\":true}",
    )?;
    assert!(
        // SAFETY: `window.0` is a live HWND owned by `HiddenWindow`.
        !unsafe { IsWindowVisible(window.0) }.as_bool()
    );
    Ok(())
}
