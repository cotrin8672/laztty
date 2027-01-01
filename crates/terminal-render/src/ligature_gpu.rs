//! Production Rune grid DX12 readback without an HWND, surface, or desktop input.
use crate::{
    GridPlacement,
    rune_font::RuneFont,
    rune_grid::{GridCursors, RuneGrid},
    test_support::{cell_with_colors, dx12_device},
};
use laztty_display::{Cell, Rgb};
#[cfg(feature = "gpu-audit")]
use rune::text::{PositionedItem, RichLayoutOptions};
use std::error::Error;
#[cfg(feature = "gpu-audit")]
use std::path::{Path, PathBuf};

mod cursor;
#[cfg(feature = "gpu-audit")]
mod grid_replay;
#[cfg(feature = "gpu-audit")]
mod pane_focus;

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
    cell_with_colors(text, FG, BG)
}

struct Offscreen {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    font: RuneFont,
    grid: RuneGrid,
}

fn target(device: &rune_gpu::Device, width: u32, height: u32) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("production ligature readback"),
        size: rune_gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn encode(
    device: &rune_gpu::Device,
    grid: &mut RuneGrid,
    view: &rune_gpu::TextureView,
    clear: rune_gpu::Color,
) -> rune_gpu::CommandEncoder {
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(clear),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        grid.draw(&mut pass);
    }
    encoder
}

impl Offscreen {
    #[cfg(feature = "gpu-audit")]
    fn new() -> TestResult<Self> {
        let font = RuneFont::new(96, Some("UDEV Gothic 35NFLG"), 11., true)?;
        assert_eq!(font.cell_size(), (9, 18));
        Self::with_adapter(font, false)
    }

    fn with_adapter(font: RuneFont, force_fallback_adapter: bool) -> TestResult<Self> {
        let (device, queue, info) = dx12_device(
            rune_gpu::PowerPreference::HighPerformance,
            force_fallback_adapter,
        )?;
        println!("ligature readback adapter: {info:?}");
        let grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
        Ok(Self {
            device,
            queue,
            font,
            grid,
        })
    }

    fn render(
        &mut self,
        cells: &[Cell],
        cols: u16,
        cursors: GridCursors<'_>,
    ) -> TestResult<Vec<u8>> {
        let clear = rune_gpu::Color {
            r: f64::from(BG.r) / 255.,
            g: f64::from(BG.g) / 255.,
            b: f64::from(BG.b) / 255.,
            a: 1.,
        };
        self.render_over(cells, cols, cursors, clear)
    }

    fn render_over(
        &mut self,
        cells: &[Cell],
        cols: u16,
        cursors: GridCursors<'_>,
        clear: rune_gpu::Color,
    ) -> TestResult<Vec<u8>> {
        let (cw, ch) = self.font.cell_size();
        let rows = (cells.len() / usize::from(cols)) as u16;
        let (width, height) = (u32::from(cols) * cw, u32::from(rows) * ch);
        self.grid.prepare(
            &mut self.font,
            cells,
            cols,
            rows,
            GridPlacement {
                viewport: (width, height),
                origin: (0, 0),
            },
            cursors,
        )?;
        let texture = target(&self.device, width, height);
        let view = texture.create_view(&Default::default());
        let mut encoder = encode(&self.device, &mut self.grid, &view, clear);
        let stride = (width * 4).next_multiple_of(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("ligature readback buffer"),
            size: u64::from(stride) * u64::from(height),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
        self.grid.grid_submitted();
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(rune_gpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.device.poll(rune_gpu::PollType::wait_indefinitely())?;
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

#[cfg(feature = "gpu-audit")]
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

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "actual DX12 GPU readback; requires installed UDEV Gothic 35NFLG"]
fn terminal_blocks_and_double_rules_reach_cell_edges() -> TestResult {
    let mut gpu = Offscreen::new()?;
    let cells = ["▐", "▛", "▎", "═", "═", "▐", "▗", "▎", " ", " "].map(cell);
    let pixels = gpu.render(&cells, 5, GridCursors::default())?;
    assert_eq!(pixels.len(), 45 * 36 * 4);
    let (foreground, background) = ([FG.r, FG.g, FG.b, 255], [BG.r, BG.g, BG.b, 255]);
    for (index, rgba) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let (column, y) = (index % 45, index / 45);
        let x = column % 9;
        let painted = match column / 9 {
            0 => x >= 5,
            1 if y < 18 => y < 9 || x < 5,
            1 => y >= 27 && x >= 5,
            2 => x < 2,
            _ => y == 7 || y == 9,
        };
        let expected = if painted { foreground } else { background };
        assert_eq!(*rgba, expected, "cell graphic pixel at ({column}, {y})");
    }
    Ok(())
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "actual DX12 GPU readback; requires installed UDEV Gothic 35NFLG"]
fn regional_flag_uses_color_and_does_not_move_the_following_cell() -> TestResult {
    let mut gpu = Offscreen::new()?;
    let mut cells = [cell("🇯🇵"), cell(""), cell("X")];
    cells[0].wide = true;
    cells[1].wide_spacer = true;
    let with_flag = gpu.render(&cells, 3, GridCursors::default())?;
    cells[0].text = "　".into();
    let blank = gpu.render(&cells, 3, GridCursors::default())?;

    let mut red_pixels = 0;
    const ROW_BYTES: usize = 27 * 4;
    let (actual_rows, _) = with_flag.as_chunks::<ROW_BYTES>();
    let (background_rows, _) = blank.as_chunks::<ROW_BYTES>();
    for (actual, background) in actual_rows.iter().zip(background_rows) {
        red_pixels += actual[..18 * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] > 140 && pixel[0] > pixel[1].saturating_add(70))
            .count();
        assert_eq!(&actual[18 * 4..], &background[18 * 4..]);
    }
    assert!(red_pixels >= 4, "the Japanese flag needs its red disc");
    Ok(())
}

#[cfg(feature = "gpu-audit")]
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
        let cols = (run.len() + 4) as u16;
        let mut cells = vec![cell(""); usize::from(cols) * 3];
        cells[usize::from(cols) + 2..usize::from(cols) + 2 + run.len()].clone_from_slice(&run);
        let joined = gpu.render(&cells, cols, GridCursors::default())?;
        let layout = gpu.grid.text_system().layout_rich_with(
            operator,
            &[],
            gpu.font.ligature_style(false, false),
            1.,
            None,
            RichLayoutOptions::default().byte_order(true),
        );
        let mut ids = Vec::new();
        for item in layout.lines().flat_map(|line| line.items()) {
            if let PositionedItem::GlyphRun(run) = item {
                ids.extend(run.glyphs().map(|glyph| glyph.id));
            }
        }
        assert!(
            ids.contains(&expected),
            "{operator}: {ids:?}, expected WezTerm glyph {expected}"
        );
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
        gpu.font.set_ligatures(false);
        assert_eq!(
            gpu.render(&cells, cols, GridCursors::default())?,
            caret,
            "disabling ligatures must draw separate cells"
        );
        gpu.font.set_ligatures(true);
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
            "{{\"source\":\"production Rune grid DX12 texture readback, no window\",\"font\":\"UDEV Gothic 35NFLG\",\"points\":11,\"dpi\":96,\"synthetic_bold\":true,\"cases\":[{}],\"non_operator_pixels_unchanged\":true}}\n",
            records.join(",")
        ),
    )?;
    println!("GPU evidence: {}", destination.display());
    Ok(())
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "requires a DX12 adapter"]
fn text_sizing_preserves_glyph_origin_when_only_the_lower_row_is_visible() -> TestResult {
    use laztty_display::{SizedText, SizedTextClip};
    let mut scene = Offscreen::with_adapter(RuneFont::new(96, None, 12., true)?, false)?;
    let (cw, ch) = scene.font.cell_size();
    let (cw, ch) = (cw as usize, ch as usize);
    let cells = vec![cell(""); 4 * 4];
    let blank = scene.render(&cells, 4, GridCursors::default())?;
    let mut block = SizedText {
        origin: [1, 1],
        size: [2, 2],
        fraction: [0, 0],
        align: [0, 0],
        text: "H".into(),
        clips: vec![SizedTextClip {
            offset: [0, 0],
            size: [2, 2],
        }],
    };
    let cursors = |block: &SizedText| {
        scene.render(
            &cells,
            4,
            GridCursors {
                sized_text: std::slice::from_ref(block),
                ..GridCursors::default()
            },
        )
    };
    let mut render = cursors;
    let full = render(&block)?;
    block.clips[0] = SizedTextClip {
        offset: [0, 1],
        size: [2, 1],
    };
    let lower = render(&block)?;
    block.fraction = [1, 2];
    block.align = [1, 1];
    block.clips[0] = SizedTextClip {
        offset: [0, 0],
        size: [2, 2],
    };
    let fractional = render(&block)?;

    let stride = cw * 4 * 4;
    let row = |pixels: &[u8], y: usize| pixels[y * stride..(y + 1) * stride].to_vec();
    assert_ne!(
        full[ch * stride..2 * ch * stride],
        blank[ch * stride..2 * ch * stride]
    );
    assert_ne!(
        full[2 * ch * stride..3 * ch * stride],
        blank[2 * ch * stride..3 * ch * stride]
    );
    assert_ne!(
        fractional[2 * ch * stride..3 * ch * stride],
        blank[2 * ch * stride..3 * ch * stride]
    );
    for y in 0..4 * ch {
        let in_lower_row = (2 * ch..3 * ch).contains(&y);
        assert_eq!(
            row(&lower, y),
            row(if in_lower_row { &full } else { &blank }, y)
        );
        if !in_lower_row {
            assert_eq!(row(&fractional, y), row(&blank, y));
        }
    }
    Ok(())
}

#[test]
fn cached_tiles_and_ligatures_match_fresh_gpu_pixels() -> TestResult {
    let font = RuneFont::new(96, Some("Consolas"), 11., true)?;
    let mut cached = Offscreen::with_adapter(font, true)?;
    cached.grid.isolate_comparison_fonts(&cached.font);
    let (cols, rows) = (16u16, 4u16);
    let mut cells = vec![cell(" "); usize::from(cols) * usize::from(rows)];
    let row_prefixes = ["a", "b", "c", "d"];
    let row_wide = ["日", "本", "語", "文"];
    let row_tail = ["\u{e0b0}", "\u{e0b2}", "🚀", "\u{e0b4}"];
    for r in 0..usize::from(rows) {
        let base = r * usize::from(cols);
        for (i, ch_s) in [
            row_prefixes[r],
            " ",
            "=",
            ">",
            " ",
            "x",
            " ",
            row_wide[r],
            "",
            " ",
            row_tail[r],
        ]
        .into_iter()
        .enumerate()
        {
            cells[base + i] = cell(ch_s);
        }
        cells[base + 10].bold = true;
        cells[base + 7].wide = true;
        cells[base + 8].wide_spacer = true;
    }

    let steps: &[(bool, Option<(u16, u16)>)] = &[
        (false, Some((5, 0))),
        (false, Some((5, 1))),
        (false, Some((2, 0))),
        (true, Some((5, 0))),
        (true, Some((5, 2))),
        (true, Some((2, 1))),
    ];
    for &(rotate, caret) in steps {
        if rotate {
            cells.rotate_left(usize::from(cols));
        }
        let cursors = GridCursors {
            caret,
            ..Default::default()
        };
        let cached_pixels = cached.render(&cells, cols, cursors)?;
        let fresh_font = RuneFont::new(96, Some("Consolas"), 11., true)?;
        let mut fresh = Offscreen::with_adapter(fresh_font, true)?;
        fresh.grid.isolate_comparison_fonts(&fresh.font);
        let fresh_pixels = fresh.render(&cells, cols, cursors)?;
        assert_eq!(
            cached_pixels, fresh_pixels,
            "rotate={rotate} caret={caret:?}"
        );
    }
    Ok(())
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "actual DX12 GPU readback; requires installed UDEV Gothic 35NFLG"]
fn udev_cached_ligature_split_and_scroll_matches_fresh_gpu_pixels() -> TestResult {
    let mut cached = Offscreen::new()?;
    let (cols, rows) = (16u16, 4u16);
    let mut cells = vec![cell(" "); usize::from(cols) * usize::from(rows)];
    let samples = ["a=>b ; != x", "c->d ; === y", "e=>f ; !== z", "g->h ; <= w"];
    for (r, line) in samples.iter().enumerate() {
        let base = r * usize::from(cols);
        for (i, ch) in line.chars().enumerate() {
            cells[base + i] = cell(&ch.to_string());
        }
    }
    let steps: &[(bool, Option<(u16, u16)>)] = &[
        (false, Some((0, 0))),
        (false, Some((5, 0))),
        (false, Some((1, 0))),
        (true, Some((7, 0))),
        (true, Some((1, 1))),
    ];
    for &(rotate, caret) in steps {
        if rotate {
            cells.rotate_left(usize::from(cols));
        }
        let cursors = GridCursors {
            caret,
            ..Default::default()
        };
        let cached_pixels = cached.render(&cells, cols, cursors)?;
        let mut fresh = Offscreen::new()?;
        let fresh_pixels = fresh.render(&cells, cols, cursors)?;
        assert_eq!(
            cached_pixels, fresh_pixels,
            "udev rotate={rotate} caret={caret:?}"
        );
    }
    Ok(())
}
