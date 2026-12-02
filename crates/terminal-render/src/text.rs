use std::collections::HashMap;
use windows::{
    Win32::Graphics::{Direct2D::*, DirectWrite::*},
    core::{BOOL, HSTRING, PCWSTR, Result, w},
};
use windows_numerics::{Matrix3x2, Vector2};

pub(crate) struct GlyphLayout {
    pub layout: IDWriteTextLayout,
    fit: Option<Matrix3x2>,
}

impl GlyphLayout {
    fn new(
        layout: IDWriteTextLayout,
        width: f32,
        height: f32,
        use_ink_bounds: bool,
    ) -> Result<Self> {
        let ink = unsafe { layout.GetOverhangMetrics()? };
        let threshold = if use_ink_bounds { 0. } else { -0.5 };
        let fit = if ink.left.max(ink.right).max(ink.top).max(ink.bottom) > threshold {
            // Some Nerd Font ornaments have a two-cell outline and a one-cell VT advance.
            // Preserve aspect ratio and leave room for the antialiasing filter.
            let margin = 1.15_f32.min(width.min(height) * 0.25);
            let sx = (width - 2. * margin) / (width + ink.left + ink.right).max(1.);
            let sy = (height - 2. * margin) / (height + ink.top + ink.bottom).max(1.);
            let scale = sx.min(sy).min(1.);
            let translate = |size: f32, before: f32, after: f32| {
                let lo = margin + before * scale;
                let hi = size - margin - (size + after) * scale;
                (size * (1. - scale) / 2.).clamp(lo, hi.max(lo))
            };
            Some(Matrix3x2 {
                M11: scale,
                M22: scale,
                M31: translate(width, ink.left, ink.right),
                M32: translate(height, ink.top, ink.bottom),
                ..Default::default()
            })
        } else {
            None
        };
        Ok(Self { layout, fit })
    }

    pub fn draw(
        &self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        bounds: &windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
        options: D2D1_DRAW_TEXT_OPTIONS,
    ) {
        unsafe {
            if let Some(mut transform) = self.fit {
                let clip = options.0 & D2D1_DRAW_TEXT_OPTIONS_CLIP.0 != 0;
                if clip {
                    target.PushAxisAlignedClip(bounds, D2D1_ANTIALIAS_MODE_ALIASED);
                }
                transform.M31 += bounds.left;
                transform.M32 += bounds.top;
                target.SetTransform(&transform);
                target.DrawTextLayout(
                    Vector2::default(),
                    &self.layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS(options.0 & !D2D1_DRAW_TEXT_OPTIONS_CLIP.0),
                );
                target.SetTransform(&Matrix3x2 {
                    M11: 1.,
                    M22: 1.,
                    ..Default::default()
                });
                if clip {
                    target.PopAxisAlignedClip();
                }
            } else {
                target.DrawTextLayout(
                    Vector2 {
                        X: bounds.left,
                        Y: bounds.top,
                    },
                    &self.layout,
                    brush,
                    options,
                );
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
            Ok(Self {
                factory,
                dpi,
                width,
                height,
                nerd,
                emoji: first_installed(&collection, &[w!("Segoe UI Emoji")]),
                primary,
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
            let layout = unsafe {
                self.factory.CreateTextLayout(
                    &units,
                    &self.formats[style],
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
                )?,
            );
        }
        Ok(&cache[text])
    }
}
