use std::collections::HashMap;
use windows::{
    Win32::Graphics::{Direct2D::*, DirectWrite::*},
    core::{BOOL, HSTRING, Interface, PCWSTR, Result, w},
};
use windows_numerics::{Matrix3x2, Vector2};

// Calibrated against the daily profile's light-on-dark and dark-on-light
// captures. Use an em fraction so zoom and monitor DPI scale the stroke.
const BOLD_OFFSET_EM: f32 = 1. / 22.;
const BOLD_OVERLAY_OPACITY: f32 = 0.94;

pub(crate) fn is_icon(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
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

pub(crate) struct GlyphLayout {
    pub layout: IDWriteTextLayout,
    fit: Option<Matrix3x2>,
    bold_offset: Option<Vector2>,
}

impl GlyphLayout {
    fn new(
        layout: IDWriteTextLayout,
        width: f32,
        height: f32,
        use_ink_bounds: bool,
        icon: bool,
        embolden: f32,
    ) -> Result<Self> {
        let ink = unsafe { layout.GetOverhangMetrics()? };
        let threshold = if use_ink_bounds { 0. } else { -0.5 };
        let fit = if ink.left.max(ink.right).max(ink.top).max(ink.bottom) > threshold {
            // Some Nerd Font ornaments have a two-cell outline and a one-cell VT advance.
            // Preserve icon height when the neighboring cell contains text.
            // Leave a filter margin to keep its ink inside the allocated columns.
            let margin = 1.15_f32.min(width.min(height) * 0.25);
            let sx = (width - 2. * margin) / (width + ink.left + ink.right).max(1.);
            let sy = (height - 2. * margin) / (height + ink.top + ink.bottom).max(1.);
            let sx = sx.min(sy).min(1.);
            let sy = if icon { sy.min(1.) } else { sx };
            let translate = |size: f32, before: f32, after: f32, scale: f32| {
                let lo = margin + before * scale;
                let hi = size - margin - (size + after) * scale;
                (size * (1. - scale) / 2.).clamp(lo, hi.max(lo))
            };
            Some(Matrix3x2 {
                M11: sx,
                M22: sy,
                M31: translate(width, ink.left, ink.right, sx),
                M32: translate(height, ink.top, ink.bottom, sy),
                ..Default::default()
            })
        } else {
            None
        };
        let bold_offset = (embolden > 0.).then(|| {
            let transform = fit.unwrap_or(Matrix3x2::identity());
            // Keep the original glyph's size. Limit only the extra impression
            // near the cell edges. Shaped/symbol runs need extra horizontal
            // filter clearance, and accented capitals need clearance above.
            let right = transform.M31 + (width + ink.right) * transform.M11;
            let top = transform.M32 - ink.top * transform.M22;
            let side_clearance = if use_ink_bounds { 0.5 } else { 1.0 };
            Vector2 {
                X: embolden.min((width - side_clearance - right).max(0.) / transform.M11),
                Y: -embolden.min((top - 1.5).max(0.) / transform.M22),
            }
        });
        Ok(Self {
            layout,
            fit,
            bold_offset,
        })
    }

    pub fn draw(
        &self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        bounds: &windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
        options: D2D1_DRAW_TEXT_OPTIONS,
    ) {
        unsafe {
            let clip = (self.fit.is_some() || self.bold_offset.is_some())
                && options.contains(D2D1_DRAW_TEXT_OPTIONS_CLIP);
            let mut options = options;
            if clip {
                target.PushAxisAlignedClip(bounds, D2D1_ANTIALIAS_MODE_ALIASED);
                options &= !D2D1_DRAW_TEXT_OPTIONS_CLIP;
            }
            let origin = if let Some(mut transform) = self.fit {
                transform.M31 += bounds.left;
                transform.M32 += bounds.top;
                target.SetTransform(&transform);
                Vector2::default()
            } else {
                Vector2 {
                    X: bounds.left,
                    Y: bounds.top,
                }
            };
            target.DrawTextLayout(origin, &self.layout, brush, options);
            if let Some(offset) = self.bold_offset {
                let opacity = brush.GetOpacity();
                brush.SetOpacity(opacity * BOLD_OVERLAY_OPACITY);
                target.DrawTextLayout(
                    origin + offset,
                    &self.layout,
                    brush,
                    options | D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                );
                brush.SetOpacity(opacity);
            }
            if self.fit.is_some() {
                target.SetTransform(&Matrix3x2::identity());
            }
            if clip {
                target.PopAxisAlignedClip();
            }
        }
    }
}

pub(crate) struct Font {
    pub factory: IDWriteFactory,
    pub dpi: u32,
    pub width: f32,
    pub height: f32,
    nerd: Option<PCWSTR>,
    emoji: Option<PCWSTR>,
    pub(crate) primary: IDWriteFont,
    pub synthetic_bold: bool,
    pub bold_face: Option<crate::bold::BoldFace>,
    baseline: i32,
    primary_is_color: bool,
    formats: Vec<IDWriteTextFormat>,
    layouts: [HashMap<String, GlyphLayout>; 8],
}

fn first_installed(collection: &IDWriteFontCollection, families: &[PCWSTR]) -> Option<PCWSTR> {
    families.iter().copied().find(|name| {
        let mut found = BOOL::default();
        unsafe { collection.FindFamilyName(*name, &mut 0, &mut found).is_ok() && found.as_bool() }
    })
}

impl Font {
    pub fn new(
        factory: IDWriteFactory,
        dpi: u32,
        requested: Option<&str>,
        points: f32,
        synthetic_bold: bool,
    ) -> Result<Self> {
        let em = points * dpi.max(48) as f32 / 72.;
        unsafe {
            let mut collection = None;
            factory.GetSystemFontCollection(&mut collection, false)?;
            let collection = collection.expect("DirectWrite returned an empty font collection");
            let requested = HSTRING::from(requested.unwrap_or("Cascadia Mono"));
            let family = first_installed(
                &collection,
                &[
                    PCWSTR(requested.as_ptr()),
                    w!("Cascadia Mono"),
                    w!("Consolas"),
                ],
            )
            .unwrap_or(w!("Courier New"));
            let mut index = 0;
            collection.FindFamilyName(family, &mut index, &mut BOOL::default())?;
            let primary = collection.GetFontFamily(index)?.GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )?;
            let nerd = first_installed(
                &collection,
                &[
                    w!("Symbols Nerd Font Mono"),
                    w!("JetBrainsMono Nerd Font Mono"),
                    w!("Hack Nerd Font Mono"),
                    w!("CaskaydiaCove Nerd Font Mono"),
                ],
            );
            let mut formats = Vec::with_capacity(4);
            for style in 0..4 {
                let format = factory.CreateTextFormat(
                    family,
                    &collection,
                    if style & 1 == 1 {
                        DWRITE_FONT_WEIGHT_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    if style & 2 == 2 {
                        DWRITE_FONT_STYLE_ITALIC
                    } else {
                        DWRITE_FONT_STYLE_NORMAL
                    },
                    DWRITE_FONT_STRETCH_NORMAL,
                    em,
                    w!("en-us"),
                )?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                formats.push(format);
            }
            let sample = factory.CreateTextLayout(&[b'M' as u16], &formats[0], 4096., 4096.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            sample.GetMetrics(&mut metrics)?;
            let mut line = [DWRITE_LINE_METRICS::default()];
            sample.GetLineMetrics(Some(&mut line), &mut 0)?;
            let width = metrics.widthIncludingTrailingWhitespace.round().max(1.);
            let height = line[0].height.ceil().max(1.);
            for format in &formats {
                format.SetLineSpacing(
                    DWRITE_LINE_SPACING_METHOD_UNIFORM,
                    height,
                    line[0].baseline.ceil(),
                )?;
                // A 3:5 font's Japanese advance can be narrower than two terminal cells.
                // Anchor both widths at the pen position so following glyphs stay on grid.
                format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            }
            let baseline = line[0].baseline.ceil() as i32;
            let bold_face = if synthetic_bold {
                crate::bold::BoldFace::open(&primary, em, baseline, width, height)
            } else {
                None
            };
            Ok(Self {
                factory,
                dpi,
                width,
                height,
                nerd,
                emoji: first_installed(&collection, &[w!("Segoe UI Emoji")]),
                primary_is_color: primary.cast::<IDWriteFont2>()?.IsColorFont().as_bool(),
                primary,
                synthetic_bold,
                bold_face,
                baseline,
                formats,
                layouts: Default::default(),
            })
        }
    }

    pub fn layout(
        &mut self,
        text: &str,
        bold: bool,
        italic: bool,
        span: usize,
    ) -> Result<&GlyphLayout> {
        let style = usize::from(bold) | (usize::from(italic) << 1);
        let cache = &mut self.layouts[(span - 1) * 4 + style];
        if !cache.contains_key(text) {
            let units: Vec<u16> = text.encode_utf16().collect();
            // Preserve the color and shaping of fallback runs. Only embolden
            // a grapheme that the configured monochrome face covers in full.
            let synthesize = bold
                && self.synthetic_bold
                && !self.primary_is_color
                && !text.contains(['\u{fe0f}', '\u{200d}'])
                && text.chars().all(|c| {
                    unsafe { self.primary.HasCharacter(c as u32) }
                        .is_ok_and(|found| found.as_bool())
                });
            let layout = unsafe {
                self.factory.CreateTextLayout(
                    &units,
                    &self.formats[if synthesize { style & !1 } else { style }],
                    self.width * span as f32,
                    self.height,
                )?
            };
            // Request one emoji face for the entire VS16 cluster, including
            // keycap digits that otherwise split across text and symbol faces.
            let fallback = if text.contains('\u{fe0f}') {
                self.emoji
            } else if let Some(first) = text.chars().next()
                && matches!(first as u32, 0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x100000..=0x10fffd)
                && !unsafe { self.primary.HasCharacter(first as u32)? }.as_bool()
            {
                self.nerd
            } else {
                None
            };
            if let Some(family) = fallback {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: units.len() as u32,
                };
                unsafe { layout.SetFontFamilyName(family, range)? };
            }
            // Bound retained COM objects for streams with arbitrarily many unique graphemes.
            if cache.len() >= 2048 {
                cache.clear();
            }
            cache.insert(
                text.to_owned(),
                GlyphLayout::new(
                    layout,
                    self.width * span as f32,
                    self.height,
                    !italic && (text.is_ascii() || (span == 2 && text.chars().nth(1).is_none())),
                    is_icon(text),
                    if synthesize {
                        (unsafe { self.formats[0].GetFontSize() }) * BOLD_OFFSET_EM
                    } else {
                        0.
                    },
                )?,
            );
        }
        Ok(&cache[text])
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.synthetic_bold != enabled {
            self.synthetic_bold = enabled;
            self.bold_face = if enabled {
                crate::bold::BoldFace::open(
                    &self.primary,
                    unsafe { self.formats[0].GetFontSize() },
                    self.baseline,
                    self.width,
                    self.height,
                )
            } else {
                None
            };
            for i in [1, 3, 5, 7] {
                self.layouts[i].clear();
            }
        }
    }

    pub fn discard_bitmaps(&mut self) {
        if let Some(face) = &mut self.bold_face {
            face.discard_bitmaps();
        }
    }
}
