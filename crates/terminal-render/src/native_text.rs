//! Independent native font selection and shaped-glyph oracle for hardware tests.
use std::collections::HashMap;
use windows::{
    Win32::Graphics::DirectWrite::*,
    core::{BOOL, HSTRING, Interface, PCWSTR, Result, w},
};

pub(crate) struct GlyphLayout {
    pub layout: IDWriteTextLayout,
}

pub(crate) struct Font {
    pub factory: IDWriteFactory,
    pub width: f32,
    pub height: f32,
    nerd: Option<PCWSTR>,
    emoji: Option<PCWSTR>,
    pub(crate) primary: IDWriteFont,
    pub synthetic_bold: bool,
    primary_is_color: bool,
    formats: Vec<IDWriteTextFormat>,
    layouts: [HashMap<String, GlyphLayout>; 8],
}

fn first_installed(collection: &IDWriteFontCollection, families: &[PCWSTR]) -> Option<PCWSTR> {
    families.iter().copied().find(|name| {
        let mut found = BOOL::default();
        // SAFETY: `collection` is a live `IDWriteFontCollection` and `*name` is a valid null-terminated UTF-16 literal.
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
        // SAFETY: `factory` is a live `IDWriteFactory` and all DirectWrite COM calls use valid strings and out-pointers.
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
                width,
                height,
                nerd,
                emoji: first_installed(&collection, &[w!("Segoe UI Emoji")]),
                primary_is_color: primary.cast::<IDWriteFont2>()?.IsColorFont().as_bool(),
                primary,
                synthetic_bold,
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
                    // SAFETY: `self.primary` is a live `IDWriteFont`.
                    unsafe { self.primary.HasCharacter(c as u32) }
                        .is_ok_and(|found| found.as_bool())
                });
            // SAFETY: `self.factory`, `units`, and the indexed `IDWriteTextFormat` are valid and live.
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
                // SAFETY: `self.primary` is a live `IDWriteFont`.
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
                // SAFETY: `layout` is live, `family` is a valid UTF-16 literal, and `range` is within `units.len()`.
                unsafe { layout.SetFontFamilyName(family, range)? };
            }
            // Bound retained COM objects for streams with arbitrarily many unique graphemes.
            if cache.len() >= 2048 {
                cache.clear();
            }
            cache.insert(text.to_owned(), GlyphLayout { layout });
        }
        Ok(&cache[text])
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.synthetic_bold != enabled {
            self.synthetic_bold = enabled;
            for i in [1, 3, 5, 7] {
                self.layouts[i].clear();
            }
        }
    }
}
