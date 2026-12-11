//! Desktop-only readback audit. Each sample has blank cells on all four sides.
use super::*;
use crate::{native_text::Font, trial::fixture};
use std::{collections::BTreeMap, ffi::c_void, sync::Arc};
use unicode_general_category::{GeneralCategory as G, get_general_category};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use windows::Win32::Graphics::DirectWrite::*;
use windows::{
    Win32::UI::WindowsAndMessaging::*,
    core::{BOOL, IUnknown, Interface, Ref, w},
};
use windows_core::implement;

// Observe the exact glyph IDs used by the cell's DirectWrite layout after
// shaping and fallback. A cmap lookup alone cannot detect fallback .notdef.
#[derive(Default)]
struct Runs {
    count: u32,
    missing: u32,
    faces: Option<Vec<String>>,
}

#[implement(IDWriteTextRenderer)]
struct Trace;

impl IDWritePixelSnapping_Impl for Trace_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const c_void) -> Result<BOOL> {
        Ok(true.into())
    }
    fn GetCurrentTransform(&self, _: *const c_void, m: *mut DWRITE_MATRIX) -> Result<()> {
        // SAFETY: DirectWrite passes a valid writable `DWRITE_MATRIX` out-pointer.
        unsafe {
            *m = DWRITE_MATRIX {
                m11: 1.,
                m22: 1.,
                ..Default::default()
            }
        };
        Ok(())
    }
    fn GetPixelsPerDip(&self, _: *const c_void) -> Result<f32> {
        Ok(1.)
    }
}

impl IDWriteTextRenderer_Impl for Trace_Impl {
    fn DrawGlyphRun(
        &self,
        ctx: *const c_void,
        _: f32,
        _: f32,
        _: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        // SAFETY: `ctx` points to our live `Runs` struct passed to `IDWriteTextLayout::Draw`, and `run` is valid for `glyphCount` glyphs.
        unsafe {
            let result = &mut *ctx.cast_mut().cast::<Runs>();
            let run = &*run;
            if run.glyphCount > 0 {
                let indices = std::slice::from_raw_parts(run.glyphIndices, run.glyphCount as usize);
                result.count += run.glyphCount;
                result.missing += indices.iter().filter(|&&id| id == 0).count() as u32;
                if let Some(faces) = &mut result.faces
                    && let Some(face) = run.fontFace.as_ref()
                {
                    let face: IDWriteFontFace3 = face.cast()?;
                    let names = face.GetFamilyNames()?;
                    let mut units = vec![0; names.GetStringLength(0)? as usize + 1];
                    names.GetString(0, &mut units)?;
                    faces.push(String::from_utf16_lossy(&units[..units.len() - 1]));
                }
            }
        }
        Ok(())
    }
    fn DrawUnderline(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }
    fn DrawStrikethrough(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }
    fn DrawInlineObject(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: Ref<IDWriteInlineObject>,
        _: BOOL,
        _: BOOL,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }
}

struct Case {
    label: String,
    text: String,
    span: usize,
    blank: bool,
    mark: bool,
}
impl Case {
    fn sample(s: &str) -> Self {
        Self {
            label: s
                .chars()
                .map(|c| format!("{:X}", c as u32))
                .collect::<Vec<_>>()
                .join("+"),
            text: s.into(),
            span: s.width().clamp(1, 2),
            blank: false,
            mark: false,
        }
    }
}

fn inventory(font: &Font) -> Result<Vec<Case>> {
    // SAFETY: `font.primary` is a live `IDWriteFont`; `ranges` is sized from the first `GetUnicodeRanges` query.
    unsafe {
        let face: IDWriteFontFace1 = font.primary.CreateFontFace()?.cast()?;
        let mut count = 0;
        let _ = face.GetUnicodeRanges(None, &mut count);
        assert!(count > 0);
        let mut ranges = vec![DWRITE_UNICODE_RANGE::default(); count as usize];
        face.GetUnicodeRanges(Some(&mut ranges), &mut count)?;
        let mut cases = Vec::new();
        let mut counts = BTreeMap::new();
        for r in ranges {
            for cp in r.first..=r.last {
                let Some(c) = char::from_u32(cp) else {
                    continue;
                };
                let mut id = 0;
                face.GetGlyphIndices(&cp, 1, &mut id)?;
                if id == 0 {
                    continue;
                }
                *counts.entry("mapped").or_insert(0) += 1;
                let category = get_general_category(c);
                if matches!(
                    category,
                    G::Control
                        | G::Format
                        | G::Unassigned
                        | G::LineSeparator
                        | G::ParagraphSeparator
                ) {
                    *counts.entry("control/format/unassigned").or_insert(0) += 1;
                    continue;
                }
                // Variation selectors change the preceding glyph. Exercise emoji VS16 in the sequence suite.
                if matches!(cp,0xfe00..=0xfe0f|0xe0100..=0xe01ef) {
                    *counts.entry("variation selector").or_insert(0) += 1;
                    continue;
                }
                let mut metrics = DWRITE_GLYPH_METRICS::default();
                face.GetDesignGlyphMetrics(&id, 1, &mut metrics, false)?;
                let blank = metrics.advanceWidth as i64
                    - i64::from(metrics.leftSideBearing)
                    - i64::from(metrics.rightSideBearing)
                    <= 0
                    || metrics.advanceHeight as i64
                        - i64::from(metrics.topSideBearing)
                        - i64::from(metrics.bottomSideBearing)
                        <= 0;
                let mark = matches!(category, G::NonspacingMark | G::EnclosingMark);
                *counts
                    .entry(if blank { "no design ink" } else { "design ink" })
                    .or_insert(0) += 1;
                if mark {
                    *counts.entry("combining with base").or_insert(0) += 1
                }
                cases.push(Case {
                    label: format!("{cp:X}"),
                    text: if mark { format!("x{c}") } else { c.to_string() },
                    span: c.width().unwrap_or(1).clamp(1, 2),
                    blank,
                    mark,
                });
            }
        }
        println!("inventory {counts:?}");
        Ok(cases)
    }
}

// A 4x3-cell slot has guard cells around a one- or two-cell grapheme.
mod reference;
mod typography;

const TILE_COLS: usize = 24;
const TILE_ROWS: usize = 12;
const TILE_W: usize = 4;
const TILE_H: usize = 3;
const PAD_X: usize = 1;
const PAD_Y: usize = 1;
const STRIDE: usize = TILE_COLS * TILE_W;

impl Renderer {
    pub(super) fn draw_cells(&mut self, frame: &Frame) -> Result<()> {
        self.draw_cells_with_cursor(frame, true)
    }

    pub(super) fn draw_cells_with_cursor(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        let texture = self.readback_texture();
        let view = texture.create_view(&Default::default());
        self.render_to(frame, focused, &view)?;
        self.last_texture = Some(texture);
        Ok(())
    }

    pub(super) fn readback_texture(&self) -> wgpu::Texture {
        self.surface
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("terminal GPU readback fixture"),
                size: wgpu::Extent3d {
                    width: self.size.0,
                    height: self.size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.surface.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
    }
}

pub(super) fn read_pixels(renderer: &Renderer) -> Result<Vec<[u8; 4]>> {
    let source = renderer
        .last_texture
        .as_ref()
        .expect("draw fixture before readback");
    read_texture(renderer, source)
}

fn read_texture(renderer: &Renderer, source: &wgpu::Texture) -> Result<Vec<[u8; 4]>> {
    use windows::{Win32::Foundation::E_FAIL, core::Error};
    let (width, height) = (source.width(), source.height());
    let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = renderer
        .surface
        .device
        .create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal readback buffer"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
    let mut encoder = renderer
        .surface
        .device
        .create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        source.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        source.size(),
    );
    renderer.surface.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |mapped| {
            let _ = tx.send(mapped);
        });
    renderer
        .surface
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    rx.recv()
        .unwrap()
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    let mut pixels: Vec<[u8; 4]> = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..width as usize * 4].as_chunks::<4>().0.iter().copied())
        .collect();
    if source.format() == wgpu::TextureFormat::Rgba8Unorm {
        for pixel in &mut pixels {
            pixel.swap(0, 2);
        }
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}

fn scan(
    renderer: &mut Renderer,
    native: &mut Font,
    cases: &[Case],
    bold: bool,
    italic: bool,
    verbose: bool,
) -> Result<()> {
    let trace: IDWriteTextRenderer = Trace.into();
    let (w, h) = renderer.cell_size();
    renderer.resize(
        w * STRIDE as u32,
        h * (TILE_ROWS * TILE_H) as u32,
        renderer.glyphs.dpi(),
    )?;
    let mut frame = fixture();
    let mut blank = frame.cells[0].clone();
    blank.text.clear();
    blank.bold = bold;
    blank.italic = italic;
    frame.cols = STRIDE as u16;
    frame.rows = (TILE_ROWS * TILE_H) as u16;
    frame.cells = Arc::new(vec![
        blank.clone();
        frame.cols as usize * frame.rows as usize
    ]);
    let mut report = BTreeMap::<&str, Vec<String>>::new();
    frame.cells_mut()[PAD_Y * STRIDE + PAD_X].text = "x".into();
    renderer.draw_cells(&frame)?;
    let base = read_pixels(renderer)?;
    let mut oracle = reference::Reference::new(renderer);
    for batch in cases.chunks(TILE_ROWS * TILE_COLS) {
        let cells = frame.cells_mut();
        cells.fill(blank.clone());
        for (i, c) in batch.iter().enumerate() {
            let col = i % TILE_COLS * TILE_W + PAD_X;
            let row = i / TILE_COLS * TILE_H + PAD_Y;
            cells[row * STRIDE + col].text.clone_from(&c.text);
            cells[row * STRIDE + col].wide = c.span == 2;
            if c.span == 2 {
                cells[row * STRIDE + col + 1].wide_spacer = true;
            }
        }
        renderer.draw_cells(&frame)?;
        let production = read_pixels(renderer)?;
        let (reference, samples) = oracle.draw(renderer, &frame, batch.len())?;
        let mut crops = Vec::new();
        for (i, (c, sample)) in batch.iter().zip(samples).enumerate() {
            let mut raw_fits = sample.contained;
            let tile_x = (i % TILE_COLS * TILE_W) as u32 * w;
            let tile_y = (i / TILE_COLS * TILE_H) as u32 * h;
            let mut ink = 0;
            let mut lost = 0u32;
            let mut max_lost = 0;
            let mut total = 0u32;
            let mut changed = false;
            let mut colored = 0u32;
            let mut weighted_x = [0u64; 2];
            let mut weights = [0u64; 2];
            for y in 0..TILE_H as u32 * h {
                let start = ((tile_y + y) * renderer.size.0 + tile_x) as usize;
                for x in 0..TILE_W as u32 * w {
                    let j = start + x as usize;
                    let [blue, green, red, a] = production[j];
                    let b = reference[j][3];
                    if !(PAD_X as u32 * w..PAD_X as u32 * w + sample.width).contains(&x)
                        || !(PAD_Y as u32 * h..(PAD_Y as u32 + 1) * h).contains(&y)
                    {
                        assert_eq!(
                            a, 0,
                            "production ink outside allocated cells: {} at ({x}, {y}) of tile ({tile_x}, {tile_y})",
                            c.label
                        );
                        raw_fits &= b == 0;
                    }
                    changed |= a != base[(y * renderer.size.0 + x) as usize][3];
                    colored += u32::from(blue != green || green != red);
                    let half = usize::from(y >= PAD_Y as u32 * h + h / 2);
                    weighted_x[half] += u64::from(a) * u64::from(x);
                    weights[half] += u64::from(a);
                    ink += u32::from(a > 0);
                    total += u32::from(b);
                    let loss = b.saturating_sub(a);
                    lost += u32::from(loss);
                    max_lost = max_lost.max(loss);
                }
            }
            let mut runs = Runs {
                faces: verbose.then(Vec::new),
                ..Default::default()
            };
            let layout = native.layout(&c.text, bold, italic, c.span)?;
            // SAFETY: `runs` remains alive on the stack for the duration of `IDWriteTextLayout::Draw`.
            unsafe {
                layout
                    .layout
                    .Draw(Some((&raw mut runs).cast()), &trace, 0., 0.)?
            };
            if !c.blank && ink == 0 {
                report.entry("empty").or_default().push(c.label.clone())
            }
            if c.text == "🇯🇵" && colored == 0 {
                report
                    .entry("missing flag color")
                    .or_default()
                    .push(c.label.clone());
            }
            if runs.missing > 0 {
                report
                    .entry("DirectWrite .notdef")
                    .or_default()
                    .push(c.label.clone())
            }
            if sample.missing {
                report
                    .entry("Rune .notdef")
                    .or_default()
                    .push(c.label.clone());
            }
            if c.mark && !c.blank && !changed {
                report
                    .entry("unchanged base")
                    .or_default()
                    .push(c.label.clone());
            }
            if matches!(c.text.as_str(), "/" | "\\") {
                assert_eq!(
                    weighted_x[0] * weights[1] > weighted_x[1] * weights[0],
                    c.text == "/",
                    "diagonal {} at ({tile_x}, {tile_y}): {weights:?} coverage, {weighted_x:?} weighted x",
                    c.label
                );
            }
            if lost > 0 && raw_fits {
                crops.push((i, lost * 100 > total * 5 && max_lost >= 32));
            } else if !raw_fits {
                report
                    .entry("fitted raw ink")
                    .or_default()
                    .push(c.label.clone());
            }
            if verbose {
                println!(
                    "{} cells={} ink={} color={} crop={:.1}% DirectWrite glyphs={} missing={} faces={:?}",
                    c.label,
                    c.span,
                    ink,
                    colored,
                    100. * lost as f64 / total.max(1) as f64,
                    runs.count,
                    runs.missing,
                    runs.faces
                );
            }
        }
        let masks = reference::unbounded_cpu_masks(renderer, &frame, &production, &crops)?;
        for (&(index, severe), matches) in crops.iter().zip(masks) {
            if matches {
                report
                    .entry("CPU fallback matched raw ink")
                    .or_default()
                    .push(batch[index].label.clone());
            } else {
                report
                    .entry("any crop")
                    .or_default()
                    .push(batch[index].label.clone());
                if severe {
                    report
                        .entry("crop >5% and peak >=32")
                        .or_default()
                        .push(batch[index].label.clone());
                }
            }
        }
    }
    for (key, ids) in &report {
        println!(
            "{key}: {} [{}]",
            ids.len(),
            ids.iter().take(24).cloned().collect::<Vec<_>>().join(" ")
        );
    }
    for regression in [
        "empty",
        "missing flag color",
        "DirectWrite .notdef",
        "Rune .notdef",
        "unchanged base",
        "any crop",
    ] {
        assert!(
            !report.contains_key(regression),
            "glyph audit found {regression}"
        );
    }
    println!("tested {} slots, bold={bold} italic={italic}", cases.len());
    Ok(())
}

#[test]
#[ignore = "exhaustive hardware readback; requires both installed audit fonts"]
fn glyph_audit() -> Result<()> {
    // SAFETY: Creates a hidden test window with valid UTF-16 literals and cleans it up before returning.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("laztty glyph audit"),
            WS_POPUP,
            0,
            0,
            960,
            720,
            None,
            None,
            None,
            None,
        )?;
        let mut renderer = Renderer::new(hwnd.0 as isize, 96, 0., None, 12.)?;
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        println!("{}", renderer.adapter_info()?);
        for (family, points) in [("Cascadia Mono", 12.), ("UDEV Gothic 35NFLG", 11.)] {
            renderer.reconfigure(96, 0., Some(family), points)?;
            let mut native = Font::new(factory.clone(), 96, Some(family), points, false)?;
            let names = native.primary.GetFontFamily()?.GetFamilyNames()?;
            let mut units = vec![0; names.GetStringLength(0)? as usize + 1];
            names.GetString(0, &mut units)?;
            let actual = String::from_utf16_lossy(&units[..units.len() - 1]);
            assert_eq!(actual, family, "install requested face before auditing it");
            println!("FONT {actual} {points}pt {:?}", renderer.cell_size());
            let cases = inventory(&native)?;
            scan(&mut renderer, &mut native, &cases, false, false, false)?;
            renderer.set_synthetic_bold(true);
            native.set_synthetic_bold(true);
            scan(&mut renderer, &mut native, &cases, true, false, false)?;
            renderer.set_synthetic_bold(false);
            let samples = [
                "/",
                "\\",
                "日",
                "語",
                "𠮷",
                "한",
                "ە",
                "x\u{301}",
                "か\u{3099}",
                "🙂",
                "👩‍💻",
                "👩🏽‍💻",
                "👍🏽",
                "👨‍👩‍👧‍👦",
                "1️⃣",
                "☀️",
                "♥︎",
                "❤️",
                "🇯🇵",
                "\u{e0b0}",
                "\u{f120}",
                "\u{f0002}",
                "─",
                "╋",
            ]
            .map(Case::sample);
            for dpi in [96, 144] {
                renderer.reconfigure(dpi, 0., Some(family), points)?;
                native = Font::new(factory.clone(), dpi, Some(family), points, false)?;
                for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                    println!("representative {family} dpi={dpi}");
                    scan(&mut renderer, &mut native, &samples, bold, italic, true)?;
                }
                renderer.set_synthetic_bold(true);
                native.set_synthetic_bold(true);
                for italic in [false, true] {
                    println!("synthetic bold {family} dpi={dpi} italic={italic}");
                    scan(&mut renderer, &mut native, &samples, true, italic, true)?;
                }
                renderer.set_synthetic_bold(false);
            }
        }
        drop(renderer);
        DestroyWindow(hwnd)?;
    }
    Ok(())
}
