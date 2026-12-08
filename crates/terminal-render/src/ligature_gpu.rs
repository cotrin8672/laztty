//! Production SugarGrid DX12 readback without an HWND, surface, or desktop input.
use crate::{
    GridPlacement,
    sugar_grid::{GridCursors, SugarGrid},
    sugar_text::GlyphRasterizer,
};
use laztty_core::{Cell, Rgb};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

mod cursor;

type TestResult<T = ()> = std::result::Result<T, Box<dyn Error>>;
const FG: Rgb = Rgb {
    r: 137,
    g: 180,
    b: 250,
};
const BG: Rgb = Rgb {
    r: 49,
    g: 50,
    b: 68,
};

fn cell(text: &str) -> Cell {
    Cell {
        text: text.into(),
        fg: FG,
        bg: BG,
        default_background: true,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    }
}

struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    raster: GlyphRasterizer,
    grid: SugarGrid,
}

impl Offscreen {
    fn new() -> TestResult<Self> {
        let raster = GlyphRasterizer::new(96, Some("UDEV Gothic 35NFLG"), 11., true)?;
        assert_eq!(raster.cell_size(), (9, 18));
        Self::with_adapter(raster, false)
    }

    fn with_adapter(raster: GlyphRasterizer, force_fallback_adapter: bool) -> TestResult<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter,
            ..Default::default()
        }))?;
        println!("ligature readback adapter: {:?}", adapter.get_info());
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let grid = SugarGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
        Ok(Self {
            device,
            queue,
            raster,
            grid,
        })
    }

    fn render(
        &mut self,
        cells: &[Cell],
        cols: u16,
        cursors: GridCursors<'_>,
    ) -> TestResult<Vec<u8>> {
        let (cw, ch) = self.raster.cell_size();
        let rows = (cells.len() / usize::from(cols)) as u16;
        let (width, height) = (u32::from(cols) * cw, u32::from(rows) * ch);
        self.grid.prepare(
            &mut self.raster,
            cells,
            cols,
            rows,
            GridPlacement {
                viewport: (width, height),
                origin: (0, 0),
            },
            cursors,
        )?;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("production ligature readback"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(BG.r) / 255.,
                            g: f64::from(BG.g) / 255.,
                            b: f64::from(BG.b) / 255.,
                            a: 1.,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.grid.draw(&mut pass);
        }
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ligature readback buffer"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        let mapped = buffer.slice(..).get_mapped_range()?;
        let pixels = mapped
            .chunks_exact(stride as usize)
            .flat_map(|row| row[..width as usize * 4].iter().copied())
            .collect();
        drop(mapped);
        buffer.unmap();
        Ok(pixels)
    }
}

fn save(path: &Path, width: u32, height: u32, pixels: &[u8]) -> TestResult {
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
    ppm.extend(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..3].iter().copied()),
    );
    std::fs::write(path, ppm)?;
    Ok(())
}

#[test]
#[ignore = "actual DX12 GPU readback; requires installed UDEV Gothic 35NFLG"]
fn inactive_pane_hsb_focus_and_alpha_gpu() -> TestResult {
    use crate::{PaneFocus, sugar_grid::GridPane};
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
    let mut gpu = Offscreen::new()?;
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
    assert!(
        gpu.raster.rasterize(&cells[14])?.unwrap().is_color,
        "exercise actual color atlas"
    );
    let left = PaneFocus {
        active: [0, 0, 5, 3],
        dividers: dividers.clone(),
        backgrounds: Vec::new(),
    };
    let right = PaneFocus {
        active: [6, 0, 6, 3],
        dividers,
        backgrounds: Vec::new(),
    };
    let footer = vec![cell("F"); usize::from(cols)];
    let footer_before = gpu.render(&footer, cols, GridCursors::default())?;
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/measurements/inactive-panes");
    std::fs::create_dir_all(&directory)?;
    let (cw, ch) = gpu.raster.cell_size();
    let (width, height) = (u32::from(cols) * cw, 3 * ch);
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
        let before = gpu.render(
            &cells,
            cols,
            GridCursors {
                pane: Some(GridPane {
                    focus: &left,
                    opacity,
                }),
                ..Default::default()
            },
        )?;
        let cache = gpu.grid.cache_state();
        let after = gpu.render(
            &cells,
            cols,
            GridCursors {
                pane: Some(GridPane {
                    focus: &right,
                    opacity,
                }),
                ..Default::default()
            },
        )?;
        assert_eq!(
            cache,
            gpu.grid.cache_state(),
            "focus swap must reuse glyph/atlas cache"
        );
        assert!(
            before
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.as_chunks::<4>().0)
                .all(|(a, b)| a[3] == b[3]),
            "HSB must preserve every pixel alpha"
        );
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
    assert_eq!(
        footer_before,
        gpu.render(&footer, cols, GridCursors::default())?,
        "footer/no-pane rendering must stay unchanged"
    );
    std::fs::write(
        directory.join("result.json"),
        "{\"passed\":true,\"opacity_cases\":[0,0.7,1],\"focus_swaps\":3,\"alpha_preserved\":true,\"glyph_cache_reused\":true,\"color_atlas_checked\":true,\"footer_unchanged\":true,\"no_hwnd\":true}",
    )?;
    Ok(())
}

#[test]
#[ignore = "actual DX12 GPU readback; requires installed UDEV Gothic 35NFLG"]
fn contextual_operators_gpu_pixels_and_boundaries() -> TestResult {
    let mut gpu = Offscreen::new()?;
    let destination =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/measurements/ligatures-gpu");
    std::fs::create_dir_all(&destination)?;
    let mut records = Vec::new();
    for (number, (operator, expected)) in [("=>", 1610), ("!=", 1538), ("->", 1507), ("===", 1608)]
        .into_iter()
        .enumerate()
    {
        let run: Vec<_> = operator.chars().map(|ch| cell(&ch.to_string())).collect();
        let ids = gpu.raster.run_glyph_ids(&run)?;
        assert!(
            ids.contains(&expected),
            "{operator}: {ids:?}, expected WezTerm glyph {expected}"
        );
        let cols = (run.len() + 4) as u16;
        let mut cells = vec![cell(""); usize::from(cols) * 3];
        cells[usize::from(cols) + 2..usize::from(cols) + 2 + run.len()].clone_from_slice(&run);
        let joined = gpu.render(&cells, cols, GridCursors::default())?;
        let selection =
            std::iter::once(usize::from(cols) + 3..=usize::from(cols) + 3).collect::<Vec<_>>();
        let isolated = gpu.render(
            &cells,
            cols,
            GridCursors {
                selection: &selection,
                ..Default::default()
            },
        )?;
        let caret = gpu.render(
            &cells,
            cols,
            GridCursors {
                caret: Some((3, 1)),
                ..Default::default()
            },
        )?;
        assert_eq!(
            isolated, caret,
            "logical caret and selected middle cell must both preserve standalone glyphs"
        );
        let difference = joined
            .as_chunks::<4>()
            .0
            .iter()
            .zip(isolated.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        assert!(difference > 0, "{operator} GPU pixels remained standalone");
        assert_eq!(
            joined,
            gpu.render(&cells, cols, GridCursors::default())?,
            "row cache did not restore contextual form"
        );
        let width = u32::from(cols) * 9;
        for (index, pixel) in joined.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (index as u32 % width, index as u32 / width);
            assert_eq!(pixel[3], 255);
            if !(18..18 + run.len() as u32 * 9).contains(&x) || !(18..36).contains(&y) {
                assert_eq!(*pixel, [BG.r, BG.g, BG.b, 255], "ink escaped logical run");
            }
        }
        save(
            &destination.join(format!("operator-{number}-joined.ppm")),
            width,
            54,
            &joined,
        )?;
        save(
            &destination.join(format!("operator-{number}-standalone.ppm")),
            width,
            54,
            &isolated,
        )?;
        let mut colored = cells.clone();
        colored[usize::from(cols) + 3].fg = Rgb {
            r: 255,
            g: 90,
            b: 90,
        };
        assert_eq!(
            gpu.render(&colored, cols, GridCursors::default())?,
            gpu.render(
                &colored,
                cols,
                GridCursors {
                    selection: &selection,
                    ..Default::default()
                }
            )?,
            "partial-color run must stay independently shaped"
        );
        records.push(format!("{{\"operator\":\"{operator}\",\"glyph_ids\":{ids:?},\"wezterm_contextual_gid\":{expected},\"different_pixels\":{difference},\"cell\":[9,18],\"cursor_and_selection_standalone\":true,\"partial_color_standalone\":true}}"));
    }
    // A contextual-cache state change must never touch the separate E0B9,
    // wide CJK, or emoji/VS16 paths in the same row.
    let mut mixed = vec![cell(""); 12];
    mixed[0] = cell("\u{e0b9}");
    mixed[2] = cell("日");
    mixed[2].wide = true;
    mixed[3].wide_spacer = true;
    mixed[5] = cell("❤️");
    mixed[5].wide = true;
    mixed[6].wide_spacer = true;
    mixed[9] = cell("=");
    mixed[10] = cell(">");
    let joined = gpu.render(&mixed, 12, GridCursors::default())?;
    let isolated = gpu.render(
        &mixed,
        12,
        GridCursors {
            caret: Some((10, 0)),
            ..Default::default()
        },
    )?;
    for y in 0..18usize {
        assert_eq!(
            &joined[(y * 108) * 4..(y * 108 + 9 * 9) * 4],
            &isolated[(y * 108) * 4..(y * 108 + 9 * 9) * 4]
        );
    }
    save(&destination.join("mixed-joined.ppm"), 108, 18, &joined)?;
    std::fs::write(
        destination.join("results.json"),
        format!(
            "{{\"source\":\"production SugarGrid DX12 texture readback, no window\",\"font\":\"UDEV Gothic 35NFLG\",\"points\":11,\"dpi\":96,\"synthetic_bold\":true,\"cases\":[{}],\"non_operator_pixels_unchanged\":true}}\n",
            records.join(",")
        ),
    )?;
    println!("GPU evidence: {}", destination.display());
    Ok(())
}
