//! Sugarloaf font discovery and Swash cluster shaping/rasterization.
//! The adapter supplies only the terminal's integer cell stride and ink placement.
use crate::sugar_text::GlyphBitmap;
use image::{Rgba, RgbaImage, imageops};
use laztty_core::Cell;
use std::{borrow::Cow, collections::HashMap};
use sugarloaf::{
    Attributes, SpanStyle, Stretch, Style, Weight,
    font::{FontLibrary, LookupAttrs, SharedData, fonts::SugarloafFonts, lookup_for_font_match},
    swash::{
        CacheKey, FontRef,
        scale::{Render, ScaleContext, Source, image::Content},
        shape::{ShapeContext, cluster::Glyph},
        text::{
            Codepoint, Script,
            cluster::{CharCluster, Emoji, Parser, Status, Token},
        },
        zeno::{Angle, Format, Transform},
    },
};
use windows::{
    Win32::Foundation::{E_FAIL, E_INVALIDARG},
    core::{Error, Result},
};

type FaceData = (SharedData, u32, CacheKey);

pub(crate) fn is_icon(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(
        chars.next(),
        Some(
            '\u{e000}'..='\u{e09f}'
            | '\u{e0d8}'..='\u{f8ff}'
            | '\u{f0000}'..='\u{ffffd}'
            | '\u{100000}'..='\u{10fffd}',
        )
    ) && chars.next().is_none()
}

pub(crate) struct Font {
    pub dpi: u32,
    pub width: f32,
    pub height: f32,
    pub synthetic_bold: bool,
    library: FontLibrary,
    faces: HashMap<usize, FaceData>,
    shape: ShapeContext,
    scale: ScaleContext,
    family: Option<String>,
    em: f32,
    baseline: i32,
    emoji: Option<usize>,
}

struct Run {
    face: FaceData,
    glyphs: Vec<Glyph>,
    bold: bool,
    italic: bool,
    variation: Option<f32>,
}

#[derive(Clone, Copy)]
struct CellFit {
    transform: Transform,
    bold_offset: [f32; 2],
}

impl Font {
    pub fn new(dpi: u32, family: Option<&str>, points: f32, synthetic_bold: bool) -> Result<Self> {
        if !points.is_finite() || points <= 0. {
            return Err(E_INVALIDARG.into());
        }
        let requested = family.unwrap_or("Cascadia Mono");
        let spec = |family: &str| SugarloafFonts {
            family: Some(family.to_owned()),
            symbol_map: Some(vec![sugarloaf::font::fonts::SymbolMap {
                start: "FE0F".into(),
                end: "FE10".into(),
                font_family: "Segoe UI Emoji".into(),
            }]),
            ..Default::default()
        };
        let (mut library, error) = FontLibrary::new(spec(requested));
        if error.is_some_and(|e| e.fonts_not_found.iter().any(|f| f.family == requested)) {
            for fallback in ["Cascadia Mono", "Consolas", "Courier New"] {
                if fallback == requested {
                    continue;
                }
                let (candidate, error) = FontLibrary::new(spec(fallback));
                library = candidate;
                if error.is_none_or(|e| e.fonts_not_found.iter().all(|f| f.family != fallback)) {
                    break;
                }
            }
        }
        let emoji = library
            .inner
            .read()
            .symbol_maps
            .as_ref()
            .and_then(|maps| maps.first())
            .map(|map| map.font_index);
        let mut font = Self {
            dpi,
            width: 1.,
            height: 1.,
            synthetic_bold,
            library,
            faces: HashMap::new(),
            shape: ShapeContext::new(),
            scale: ScaleContext::new(),
            family: family.map(str::to_owned),
            em: 1.,
            baseline: 1,
            emoji,
        };
        font.reconfigure(dpi, points)?;
        Ok(font)
    }

    pub fn reconfigure(&mut self, dpi: u32, points: f32) -> Result<()> {
        let em = points * dpi.max(48) as f32 / 72.;
        let data = self.face(0)?;
        let face = FontRef {
            data: data.0.as_ref(),
            offset: data.1,
            key: data.2,
        };
        let width = (face
            .glyph_metrics(&[])
            .advance_width(face.charmap().map('M'))
            * em
            / f32::from(face.metrics(&[]).units_per_em))
        .round()
        .max(1.);
        let (ascent, descent, leading) = self
            .library
            .inner
            .write()
            .get_font_metrics(&0, em)
            .ok_or_else(|| Error::new(E_FAIL, "Sugarloaf primary font metrics unavailable"))?;
        // Rich-text metrics ceil the line height, retaining the daily profile's
        // 9x18 cells and top-to-baseline rounding at 11pt/96dpi.
        self.dpi = dpi;
        self.em = em;
        self.width = width;
        self.height = (ascent + descent + leading).ceil().max(1.);
        self.baseline = ascent.ceil() as i32;
        Ok(())
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        self.synthetic_bold = enabled;
    }
    pub fn family(&self) -> Option<&str> {
        self.family.as_deref()
    }

    fn face(&mut self, id: usize) -> Result<FaceData> {
        if let Some(data) = self.faces.get(&id) {
            return Ok(data.clone());
        }
        let data = self
            .library
            .inner
            .read()
            .get_data(&id)
            .ok_or_else(|| Error::new(E_FAIL, "Sugarloaf resolved font has no data"))?;
        self.faces.insert(id, data.clone());
        Ok(data)
    }

    fn runs(&mut self, cell: &Cell) -> Result<Vec<Run>> {
        let primary_data = self.face(0)?;
        let primary = FontRef {
            data: primary_data.0.as_ref(),
            offset: primary_data.1,
            key: primary_data.2,
        };
        // Segoe's keycap GSUB sequence omits VS16; Swash otherwise retains it
        // between the digit and enclosing mark. Presentation still selects the
        // color face from the original cluster below.
        let text = if cell.text.contains('\u{20e3}') {
            Cow::Owned(cell.text.replace('\u{fe0f}', ""))
        } else {
            Cow::Borrowed(cell.text.as_str())
        };
        let script = cell
            .text
            .chars()
            .map(|ch| ch.script())
            .find(|script| !matches!(script, Script::Common | Script::Inherited | Script::Unknown))
            .unwrap_or(Script::Latin);
        let mut parser = Parser::new(
            script,
            text.char_indices().map(|(offset, ch)| Token {
                ch,
                offset: offset as u32,
                len: ch.len_utf8() as u8,
                info: ch.properties().into(),
                data: 0,
            }),
        );
        let mut cluster = CharCluster::new();
        let mut runs = Vec::new();
        while parser.next(&mut cluster) {
            let styled_bold = cell.bold && !self.synthetic_bold;
            let style = SpanStyle {
                font_attrs: Attributes::new(
                    Stretch::NORMAL,
                    if styled_bold {
                        Weight::BOLD
                    } else {
                        Weight::NORMAL
                    },
                    if cell.italic {
                        Style::Italic
                    } else {
                        Style::Normal
                    },
                ),
                ..Default::default()
            };
            // The public cluster matcher does not discover system fonts itself.
            // Prime its FontLibrary cascade before matching the complete cluster.
            for ch in cluster.chars() {
                self.library.resolve_font_for_char(ch.ch, &style, None);
            }
            let mut primary_cluster = cluster;
            let primary_complete =
                primary_cluster.map(|ch| primary.charmap().map(ch)) == Status::Complete;
            let id = if cluster.info().emoji() == Emoji::Color
                || (cluster.info().emoji() == Emoji::Default && !primary_complete)
                || cell.text.contains('\u{fe0f}')
            {
                *self.emoji.get_or_insert_with(|| {
                    self.library
                        .resolve_font_for_char('👩', &SpanStyle::default(), None)
                        .0
                })
            } else {
                lookup_for_font_match(
                    &mut cluster,
                    &mut Default::default(),
                    &self.library.inner.read(),
                    (styled_bold || cell.italic).then_some(LookupAttrs {
                        bold: styled_bold,
                        italic: cell.italic,
                    }),
                )
                .map_or(0, |found| found.0)
            };
            let data = self.face(id)?;
            let face = FontRef {
                data: data.0.as_ref(),
                offset: data.1,
                key: data.2,
            };
            cluster.map(|ch| face.charmap().map(ch));
            let (bold, italic, variation, features) = {
                let lib = self.library.inner.read();
                let font = lib.get(&id);
                (
                    font.should_embolden
                        || (cell.bold && self.synthetic_bold && id <= 1 && !font.is_emoji),
                    font.should_italicize,
                    font.wght_variation,
                    lib.features.clone(),
                )
            };
            let variation_setting = variation.map(|value| sugarloaf::swash::Setting {
                tag: u32::from_be_bytes(*b"wght"),
                value,
            });
            let mut shaper = self
                .shape
                .builder(face)
                .script(script)
                .size(self.em)
                .features(features.iter().copied())
                .variations(variation_setting)
                .build();
            shaper.add_cluster(&cluster);
            let mut glyphs = Vec::new();
            shaper.shape_with(|cluster| glyphs.extend_from_slice(cluster.glyphs));
            runs.push(Run {
                face: data,
                glyphs,
                bold,
                italic,
                variation,
            });
        }
        Ok(runs)
    }

    fn run_bounds(&mut self, runs: &[Run], hint: bool) -> Option<[f32; 4]> {
        let mut ink = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        let mut pen = 0.;
        for run in runs {
            let face = FontRef {
                data: run.face.0.as_ref(),
                offset: run.face.1,
                key: run.face.2,
            };
            if face.table(u32::from_be_bytes(*b"COLR")).is_some() {
                return None;
            }
            let variation = run.variation.map(|value| sugarloaf::swash::Setting {
                tag: u32::from_be_bytes(*b"wght"),
                value,
            });
            let mut scaler = self
                .scale
                .builder(face)
                .size(self.em)
                .hint(hint)
                .variations(variation)
                .build();
            for glyph in &run.glyphs {
                let mut outline = scaler.scale_outline(glyph.id)?;
                if run.italic {
                    outline.transform(&Transform::skew(
                        Angle::from_degrees(14.),
                        Angle::from_degrees(0.),
                    ));
                }
                let bounds = outline.bounds();
                ink[0] = ink[0].min(pen + glyph.x + bounds.min.x);
                ink[1] = ink[1].min(self.baseline as f32 - glyph.y - bounds.max.y);
                ink[2] = ink[2].max(pen + glyph.x + bounds.max.x);
                ink[3] = ink[3].max(self.baseline as f32 - glyph.y - bounds.min.y);
                pen += glyph.advance;
            }
        }
        Some(ink)
    }

    fn narrow_fit(&mut self, cell: &Cell, runs: &[Run]) -> Option<CellFit> {
        // Overflowing narrow non-ASCII ornaments use their font outline,
        // advance and baseline. Keep the previous layout's filter clearance;
        // fitting a tight bitmap to the full cell erases that clearance and
        // makes tall separators touch both row edges. Naturally fitting glyphs,
        // wide text, icons and shaped/color clusters retain their natural path.
        if cell.wide
            || is_icon(&cell.text)
            || cell.text.is_ascii()
            || cell.text.chars().count() != 1
        {
            return None;
        }
        let hinted = self.run_bounds(runs, true)?;
        if hinted[0] >= 0. && hinted[1] >= 0. && hinted[2] <= self.width && hinted[3] <= self.height
        {
            return None;
        }
        let ink = self.run_bounds(runs, false)?;
        let overhang = [-ink[0], -ink[1], ink[2] - self.width, ink[3] - self.height];
        let margin = 1.15_f32.min(self.width.min(self.height) * 0.25);
        let scale = ((self.width - 2. * margin) / (ink[2] - ink[0]).max(1.))
            .min((self.height - 2. * margin) / (ink[3] - ink[1]).max(1.))
            .min(1.);
        let translate = |size: f32, before: f32, after: f32| {
            let lo = margin + before * scale;
            let hi = size - margin - (size + after) * scale;
            (size * (1. - scale) / 2.).clamp(lo, hi.max(lo))
        };
        let x = translate(self.width, overhang[0], overhang[2]);
        let y = translate(self.height, overhang[1], overhang[3]);
        // Swash outlines use an upward baseline axis; the terminal uses a
        // downward top-left axis. Apply the cell transform before rasterizing.
        let offset = self.em / 22. * scale;
        Some(CellFit {
            transform: Transform::new(
                scale,
                0.,
                0.,
                scale,
                x,
                self.baseline as f32 * (1. - scale) - y,
            ),
            // Retain the fitted layout's bounded synthetic impression. Outline
            // expansion can consume its reserved side margins on hairlines.
            bold_offset: [
                offset.min((self.width - 1. - x - ink[2] * scale).max(0.)),
                offset.min((y + ink[1] * scale - 1.5).max(0.)),
            ],
        })
    }

    pub fn rasterize(&mut self, cell: &Cell, unclipped: bool) -> Result<Option<GlyphBitmap>> {
        let runs = self.runs(cell)?;
        let fit = if unclipped {
            None
        } else {
            self.narrow_fit(cell, &runs)
        };
        let available = (
            self.width as u32
                * if cell.wide || is_icon(&cell.text) {
                    2
                } else {
                    1
                },
            self.height as u32,
        );
        self.rasterize_runs(runs, available, fit, unclipped)
    }

    fn shape_ascii_run(&mut self, cells: &[Cell]) -> Result<Option<Run>> {
        let Some(first) = cells.first() else {
            return Ok(None);
        };
        if !(2..=64).contains(&cells.len())
            || cells.iter().any(|cell| {
                cell.wide
                    || cell.wide_spacer
                    || cell.text.len() != 1
                    || !cell.text.as_bytes()[0].is_ascii_punctuation()
                    || cell.bold != first.bold
                    || cell.italic != first.italic
            })
        {
            return Ok(None);
        }
        let Some(mut run) = self.runs(first)?.into_iter().next() else {
            return Ok(None);
        };
        let face = FontRef {
            data: run.face.0.as_ref(),
            offset: run.face.1,
            key: run.face.2,
        };
        let text: String = cells.iter().map(|cell| cell.text.as_str()).collect();
        if text.chars().any(|ch| face.charmap().map(ch) == 0) {
            return Ok(None);
        }
        let variation = run.variation.map(|value| sugarloaf::swash::Setting {
            tag: u32::from_be_bytes(*b"wght"),
            value,
        });
        let features = self.library.inner.read().features.clone();
        let mut shaper = self
            .shape
            .builder(face)
            .script(Script::Latin)
            .size(self.em)
            .features(features.iter().copied())
            .variations(variation)
            .build();
        shaper.add_str(&text);
        run.glyphs.clear();
        shaper.shape_with(|cluster| {
            let mut x = cluster.source.start as f32 * self.width;
            for glyph in cluster.glyphs {
                run.glyphs.push(Glyph {
                    x: x + glyph.x,
                    advance: 0.,
                    ..*glyph
                });
                x += glyph.advance;
            }
        });
        if run.glyphs.iter().any(|glyph| glyph.id == 0) {
            return Ok(None);
        }
        Ok(Some(run))
    }

    pub fn rasterize_run(&mut self, cells: &[Cell]) -> Result<Option<GlyphBitmap>> {
        let Some(run) = self.shape_ascii_run(cells)? else {
            return Ok(None);
        };
        let face = FontRef {
            data: run.face.0.as_ref(),
            offset: run.face.1,
            key: run.face.2,
        };
        let individual: Vec<_> = cells
            .iter()
            .map(|cell| face.charmap().map(cell.text.as_bytes()[0] as char))
            .collect();
        if run.glyphs.iter().map(|glyph| glyph.id).eq(individual) {
            return Ok(None);
        }
        let available = (cells.len() as u32 * self.width as u32, self.height as u32);
        let Some(bitmap) = self.rasterize_runs(vec![run], available, None, true)? else {
            return Ok(None);
        };
        let Some(ink) = RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.rgba) else {
            return Ok(None);
        };
        // Each source cluster starts on its integer terminal column. Clip only
        // at this run's boundary; fitting its combined ink would move columns.
        let mut tile = RgbaImage::new(available.0, available.1);
        imageops::overlay(
            &mut tile,
            &ink,
            i64::from(bitmap.left),
            i64::from(bitmap.top),
        );
        Ok(Some(GlyphBitmap {
            width: available.0,
            height: available.1,
            left: 0,
            top: 0,
            rgba: tile.into_raw(),
            is_color: bitmap.is_color,
        }))
    }

    #[cfg(test)]
    pub fn run_glyph_ids(&mut self, cells: &[Cell]) -> Result<Vec<u16>> {
        Ok(self.shape_ascii_run(cells)?.map_or_else(Vec::new, |run| {
            run.glyphs.into_iter().map(|glyph| glyph.id).collect()
        }))
    }

    fn rasterize_runs(
        &mut self,
        runs: Vec<Run>,
        available: (u32, u32),
        fit: Option<CellFit>,
        unclipped: bool,
    ) -> Result<Option<GlyphBitmap>> {
        let mut pieces = Vec::new();
        let mut pen = 0_f32;
        for run in runs {
            let face = FontRef {
                data: run.face.0.as_ref(),
                offset: run.face.1,
                key: run.face.2,
            };
            let variation = run.variation.map(|value| sugarloaf::swash::Setting {
                tag: u32::from_be_bytes(*b"wght"),
                value,
            });
            let mut scaler = self
                .scale
                .builder(face)
                .size(self.em)
                .hint(fit.is_none())
                .variations(variation)
                .build();
            let has_colr = face.table(u32::from_be_bytes(*b"COLR")).is_some();
            for glyph in run.glyphs {
                let bitmap = sugarloaf::font::select_color_bitmap(face, glyph.id, self.em);
                let sources = bitmap.map_or_else(
                    || vec![Source::ColorOutline(0), Source::Outline],
                    |bitmap| vec![Source::ColorOutline(0), bitmap, Source::Outline],
                );
                let color = has_colr
                    .then(|| {
                        sugarloaf::glyph_protocol::rasterize_font_glyph(
                            face.data,
                            face.offset,
                            glyph.id,
                            self.em,
                        )
                    })
                    .flatten();
                let transform = match (run.italic, fit) {
                    (true, Some(fit)) => Some(
                        Transform::skew(Angle::from_degrees(14.), Angle::from_degrees(0.))
                            .then(&fit.transform),
                    ),
                    (true, None) => Some(Transform::skew(
                        Angle::from_degrees(14.),
                        Angle::from_degrees(0.),
                    )),
                    (false, fit) => fit.map(|fit| fit.transform),
                };
                let mut render = |transform, bold| {
                    Render::new(&sources)
                        .format(Format::Alpha)
                        .embolden(if bold { self.em / 48. } else { 0. })
                        .transform(transform)
                        .render(&mut scaler, glyph.id)
                };
                let image = color.or_else(|| render(transform, run.bold && fit.is_none()));
                let impression = fit.filter(|_| run.bold).and_then(|fit| {
                    render(
                        transform.map(|t| t.then_translate(fit.bold_offset[0], fit.bold_offset[1])),
                        false,
                    )
                });
                for (mut image, opacity) in image
                    .into_iter()
                    .map(|i| (i, 1.))
                    .chain(impression.map(|i| (i, 0.94)))
                {
                    if image.placement.width == 0 || image.placement.height == 0 {
                        continue;
                    }
                    sugarloaf::font::normalize_color_bitmap(&mut image);
                    let color = image.content == Content::Color;
                    let mut rgba = if color {
                        image.data
                    } else {
                        image
                            .data
                            .into_iter()
                            .flat_map(|a| [255, 255, 255, (f32::from(a) * opacity).round() as u8])
                            .collect()
                    };
                    if color {
                        unpremultiply(&mut rgba);
                    }
                    let scale = fit.map_or(1., |fit| fit.transform.xx);
                    let left = ((pen + glyph.x) * scale).round() as i32 + image.placement.left;
                    let top =
                        self.baseline - (glyph.y * scale).round() as i32 - image.placement.top;
                    if let Some(pixels) =
                        RgbaImage::from_raw(image.placement.width, image.placement.height, rgba)
                    {
                        pieces.push((left, top, pixels, color));
                    }
                }
                pen += glyph.advance;
            }
        }
        if pieces.is_empty() {
            return Ok(None);
        }
        let left = pieces.iter().map(|p| p.0).min().unwrap();
        let top = pieces.iter().map(|p| p.1).min().unwrap();
        let right = pieces
            .iter()
            .map(|p| p.0 + p.2.width() as i32)
            .max()
            .unwrap();
        let bottom = pieces
            .iter()
            .map(|p| p.1 + p.2.height() as i32)
            .max()
            .unwrap();
        let is_color = pieces.iter().any(|p| p.3);
        let mut pixels = RgbaImage::from_pixel(
            (right - left) as u32,
            (bottom - top) as u32,
            if is_color {
                Rgba([0, 0, 0, 0])
            } else {
                Rgba([255, 255, 255, 0])
            },
        );
        for (x, y, piece, _) in pieces {
            imageops::overlay(&mut pixels, &piece, i64::from(x - left), i64::from(y - top));
        }
        if unclipped {
            return Ok(Some(GlyphBitmap {
                width: pixels.width(),
                height: pixels.height(),
                left,
                top,
                rgba: pixels.into_raw(),
                is_color,
            }));
        }
        // Fold only an antialias fringe crossing the right cell edge. Moving
        // or scaling the whole mask changes stems that already fit the grid.
        if !is_color
            && left >= 0
            && pixels.width() > 1
            && right == available.0 as i32 + 1
            && (0..pixels.height()).all(|y| pixels.get_pixel(pixels.width() - 1, y)[3] < 255)
        {
            let last = pixels.width() - 1;
            for y in 0..pixels.height() {
                let fringe = pixels.get_pixel(last, y)[3];
                let edge = &mut pixels.get_pixel_mut(last - 1, y)[3];
                *edge = edge.saturating_add(fringe);
            }
            let height = pixels.height();
            pixels = imageops::crop_imm(&pixels, 0, 0, last, height).to_image();
        }
        let scale = (available.0 as f32 / pixels.width() as f32)
            .min(available.1 as f32 / pixels.height() as f32)
            .min(1.);
        if scale < 1. {
            for pixel in pixels.pixels_mut() {
                for ch in 0..3 {
                    pixel[ch] = ((u16::from(pixel[ch]) * u16::from(pixel[3]) + 127) / 255) as u8;
                }
            }
            pixels = imageops::resize(
                &pixels,
                (pixels.width() as f32 * scale).floor().max(1.) as u32,
                (pixels.height() as f32 * scale).floor().max(1.) as u32,
                imageops::FilterType::Triangle,
            );
            unpremultiply(pixels.as_mut());
        }
        // Keep the natural pen/baseline unless the ink would leave its cells.
        let left = left.clamp(0, (available.0 - pixels.width()) as i32);
        let top = top.clamp(0, (available.1 - pixels.height()) as i32);
        Ok(Some(GlyphBitmap {
            width: pixels.width(),
            height: pixels.height(),
            left,
            top,
            rgba: pixels.into_raw(),
            is_color,
        }))
    }

    #[cfg(test)]
    pub fn missing_glyphs(&mut self, cell: &Cell) -> Result<usize> {
        Ok(self
            .runs(cell)?
            .iter()
            .flat_map(|run| &run.glyphs)
            .filter(|g| g.id == 0)
            .count())
    }
}

fn unpremultiply(bytes: &mut [u8]) {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = (u32::from(*channel) * 255 + alpha / 2)
                .checked_div(alpha)
                .unwrap_or(0)
                .min(255) as u8;
        }
    }
}

#[cfg(test)]
#[test]
fn missing_metrics_preserve_font_dimensions() -> Result<()> {
    let mut font = Font::new(96, None, 11., false)?;
    let dimensions = |f: &Font| (f.dpi, f.em, f.width, f.height, f.baseline);
    let before = dimensions(&font);
    // The face bytes are cached, but metrics for the new size still need the primary entry.
    font.library.inner.write().inner.remove(&0);
    assert!(font.reconfigure(144, 11.).is_err());
    assert_eq!(dimensions(&font), before);
    Ok(())
}
