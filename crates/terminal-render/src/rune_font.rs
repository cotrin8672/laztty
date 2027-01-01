use laztty_display::Cell;
use lru::LruCache;
use rune::{
    Family, Runtime, TextStyle,
    text::{LineHeightMode, RichLayoutOptions, TextSystem, ascii_metrics, ink, lend},
};
use windows::{
    Win32::Foundation::{E_FAIL, E_INVALIDARG},
    core::{Error, Result},
};

use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::sync::OnceLock;

mod bounds;
mod color_fonts;
use bounds::RasterBounds;
pub(crate) use color_fonts::is_night_blue;

const MONO_FALLBACKS: &str = "Cascadia Mono, Consolas, Courier New, ui-monospace";

/// Upper bound on memoized fit results; a full row set is well under this.
const FIT_CACHE_CAP: usize = 4096;

pub(crate) fn private_icon(text: &str) -> bool {
    if is_night_blue(text) {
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

pub(crate) fn night_blue_spans_next(cell: &Cell, next: Option<&Cell>) -> bool {
    is_night_blue(&cell.text)
        && next.is_some_and(|next| {
            matches!(next.text.as_str(), "" | " ")
                && !next.wide
                && !next.wide_spacer
                && next.bg == cell.bg
                && next.default_background == cell.default_background
                && next.underline.is_none()
                && !next.strikeout
        })
}

pub(crate) struct RuneFont {
    dpi: u32,
    cell: (u32, u32),
    mono: String,
    symbols: String,
    regular: TextStyle,
    cap_center_y: f32,
    fixed_pitch: [bool; 4],
    bounds: RefCell<RasterBounds>,
    synthetic_bold: bool,
    ligatures: bool,
    /// `fit` depends only on this font's fixed metrics, the cell text and the
    /// requested style, so its results stay valid across frames.
    fits: RefCell<LruCache<FitKey, (TextStyle, Option<CellFit>)>>,
}

type FitKey = (laztty_display::SmolStr, u16, bool, bool);

#[derive(Clone, PartialEq)]
pub(crate) struct CellFit {
    pub(crate) style: TextStyle,
    pub(crate) offset: [f32; 2],
    pub(crate) raster: CellRaster,
}

#[derive(Clone, PartialEq)]
pub(crate) enum CellRaster {
    Glyph {
        stroke: f32,
    },
    FittedOutline {
        scale: f32,
        impression: Option<[f32; 2]>,
    },
}

impl RuneFont {
    pub(crate) fn new(
        dpi: u32,
        family: Option<&str>,
        points: f32,
        synthetic_bold: bool,
    ) -> Result<Self> {
        let em = points * dpi.max(48) as f32 / 72.0;
        if !em.is_finite() || em <= 0.0 || em >= i32::MAX as f32 {
            return Err(E_INVALIDARG.into());
        }

        let mono = family
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .map_or_else(
                || MONO_FALLBACKS.to_owned(),
                |family| format!("{family}, {MONO_FALLBACKS}"),
            );
        let symbols = with_nerd_families(&mono);
        color_fonts::register();
        let mut text = TextSystem::new(&[], (&symbols, &mono));
        // Measure the face Rune actually resolves, at scale 1 because the
        // terminal already supplies its geometry in physical pixels.
        let regular = TextStyle::new(em, 400.0).mono().optical_size(points);
        let layout = text.layout_rich_with(
            "M",
            &[],
            regular,
            1.0,
            None,
            RichLayoutOptions::default().line_height_mode(LineHeightMode::FontMetrics),
        );
        let run = layout
            .lines()
            .next()
            .and_then(|line| line.runs().next())
            .ok_or_else(|| Error::new(E_FAIL, "Rune primary font metrics unavailable"))?;
        let advance = run.advance();
        let metrics = run.font_metrics();
        // Preserve the terminal's integer cell metrics. The previous grid
        // reserved a font line gap on each side before rounding up.
        let line_height = f64::from(metrics.ascent)
            + f64::from(metrics.descent)
            + 2.0 * f64::from(metrics.leading);
        if !advance.is_finite() || advance <= 0.0 || !line_height.is_finite() || line_height <= 0.0
        {
            return Err(Error::new(E_FAIL, "Rune primary font metrics unavailable"));
        }
        let width = advance.round().max(1.0);
        let height = line_height.ceil().max(1.0) as f32;

        let regular = regular.lh(height).tracking(width - advance);
        // Round the descender and bottom half of the leading within the
        // integer cell. A regular line layout rounds its baseline separately.
        let baseline = height - (metrics.descent + metrics.leading).ceil();
        let shaped = text.layout_rich_with(
            "M",
            &[],
            regular,
            1.,
            None,
            RichLayoutOptions::default().byte_order(true),
        );
        let shaped_baseline = shaped
            .lines()
            .next()
            .map_or(baseline, |line| line.metrics().baseline);
        // Rune distributes line-height changes above and below the baseline.
        // Keep top-aligned ink inside the cell when the adjustment is upward.
        let regular = regular.lh(height + 2. * (baseline - shaped_baseline).max(0.));
        let fixed_pitch = lend(&mut text, || {
            [(false, false), (false, true), (true, false), (true, true)].map(|(bold, italic)| {
                let style = styled(regular, bold, italic);
                ascii_metrics(style)
                    .is_some_and(|(_, advance, fixed)| fixed && (width - advance).abs() < 0.001)
            })
        });
        let mut bounds = RasterBounds::new(text);
        let cap_center_y = bounds
            .measure("H", regular, 0.)
            .map_or(height * 0.5, |([_, top, _, bottom], _)| {
                (top + bottom) * 0.5
            });
        #[expect(
            clippy::cast_sign_loss,
            reason = "cell width and height are clamped to at least 1"
        )]
        let cell = (width as u32, height as u32);
        Ok(Self {
            dpi,
            cell,
            mono,
            symbols,
            regular,
            cap_center_y,
            fixed_pitch,
            bounds: RefCell::new(bounds),
            synthetic_bold,
            ligatures: true,
            fits: RefCell::new(LruCache::new(
                NonZeroUsize::new(FIT_CACHE_CAP).expect("fit cache cap is nonzero"),
            )),
        })
    }

    pub(crate) fn configure<S: 'static>(&self, runtime: &mut Runtime<S>) {
        runtime.set_font_families(&self.symbols, &self.mono);
    }

    pub(crate) fn begin_frame(&mut self) {
        self.bounds.get_mut().begin_frame();
    }

    pub(crate) fn cell_size(&self) -> (u32, u32) {
        self.cell
    }

    pub(crate) fn dpi(&self) -> u32 {
        self.dpi
    }

    pub(crate) fn ligatures(&self) -> bool {
        self.ligatures
    }

    pub(crate) fn set_ligatures(&mut self, enabled: bool) {
        self.ligatures = enabled;
    }

    pub(crate) fn synthetic_bold(&self) -> bool {
        self.synthetic_bold
    }

    pub(crate) fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.synthetic_bold != enabled {
            self.synthetic_bold = enabled;
            self.fits.get_mut().clear();
        }
    }

    pub(crate) fn style(&self, bold: bool, italic: bool) -> TextStyle {
        styled(self.regular, bold && !self.synthetic_bold, italic)
    }

    pub(crate) fn cell_style(
        &self,
        text: &str,
        bold: bool,
        italic: bool,
        columns: u16,
    ) -> TextStyle {
        if is_night_blue(text) {
            let mut style = self
                .regular
                .family(Family::Named(color_fonts::NIGHT_BLUE_FAMILY));
            if columns > 1 {
                style.size *= 1.2;
            }
            let available = (self.cell.0 as f32 * f32::from(columns)).min(self.cell.1 as f32);
            style.size = style.size.min(available / color_fonts::NIGHT_BLUE_ADVANCE);
            style
        } else {
            color_fonts::flag_style(text, self.style(bold, italic))
        }
    }

    pub(crate) fn ligature_style(&self, bold: bool, italic: bool) -> TextStyle {
        // Rune disables contextual substitutions in its Mono slot. The Sans
        // slot resolves the same primary font and allows contextual shaping.
        self.symbol_style(bold, italic)
    }

    pub(crate) fn symbol_style(&self, bold: bool, italic: bool) -> TextStyle {
        self.style(bold, italic).family(Family::Sans)
    }

    pub(crate) fn needs_positioned_cell(&self, bold: bool, italic: bool) -> bool {
        let face = usize::from(bold && !self.synthetic_bold) * 2 + usize::from(italic);
        !self.fixed_pitch[face]
    }

    /// Fits glyph ink at its rendered pixel size to the allocated cells.
    pub(crate) fn fit(
        &self,
        text: &str,
        columns: u16,
        style: TextStyle,
        bold: bool,
    ) -> Option<CellFit> {
        // The style is cached alongside the result because callers derive it
        // from the cell (color fonts, icons) as well as from bold and italic.
        let key = (text.into(), columns, bold, style.italic);
        let cached = self
            .fits
            .borrow_mut()
            .get(&key)
            .filter(|(cached, _)| *cached == style)
            .map(|(_, fit)| fit.clone());
        if let Some(fit) = cached {
            return fit;
        }
        let fit = self.fit_uncached(text, columns, style, bold);
        self.memoize(key, style, fit.clone());
        fit
    }

    fn memoize(&self, key: FitKey, style: TextStyle, fit: Option<CellFit>) {
        self.fits.borrow_mut().put(key, (style, fit));
    }

    fn fit_uncached(
        &self,
        text: &str,
        columns: u16,
        mut style: TextStyle,
        bold: bool,
    ) -> Option<CellFit> {
        if is_night_blue(text) {
            let width = self.cell.0 as f32 * f32::from(columns);
            let advance = style.size * color_fonts::NIGHT_BLUE_ADVANCE;
            let y = self.bounds.borrow_mut().measure(text, style, 0.).map_or(
                0.,
                |([_, top, _, bottom], _)| {
                    let offset = (self.cap_center_y - (top + bottom) * 0.5).round();
                    offset.clamp(-top, (self.cell.1 as f32 - bottom).max(-top))
                },
            );
            return Some(CellFit {
                style,
                offset: [(width - advance).max(0.) / 2., y],
                raster: CellRaster::Glyph { stroke: 0. },
            });
        }
        let mut stroke = if bold && self.synthetic_bold {
            style.size / 48.0
        } else {
            0.0
        };
        let [x, y, w, h] = ink(text, style)?.bounds;
        let left = [x - stroke, y - stroke];
        let right = [x + w + stroke, y + h + stroke];
        let size = [f32::from(columns) * self.cell.0 as f32, self.cell.1 as f32];
        let near_edge = (0..2).any(|axis| left[axis] < 0.75 || right[axis] > size[axis] - 0.75);
        if !near_edge && stroke == 0. {
            return None;
        }
        // Keep ordinary text on the same font metrics and baseline. The tile's
        // cell clip handles overhanging pixels without shrinking individual letters.
        if text.len() == 1 && text.is_ascii() {
            return Some(CellFit {
                style,
                offset: [0.; 2],
                raster: CellRaster::Glyph { stroke },
            });
        }
        let outline = [x, y, x + w, y + h];
        let with_stroke = [left[0], left[1], right[0], right[1]];
        // Rune's resolution-independent measurement can extend past a cell
        // while the hinted glyph at its displayed size fits it exactly.
        let (natural, measured) = self
            .bounds
            .borrow_mut()
            .measure(text, style, stroke)
            .unwrap_or((outline, with_stroke));
        let overflows = |[l, t, r, b]: [f32; 4]| l < 0. || t < 0. || r > size[0] || b > size[1];
        if !overflows(measured) {
            return Some(CellFit {
                style,
                offset: [0.; 2],
                raster: CellRaster::Glyph { stroke },
            });
        }
        let natural_overflow = overflows(natural);
        // Oversized single-column ornaments retain the earlier outline fit.
        // Wide glyphs and font-dependent icons can already use two columns.
        let fit_outline =
            natural_overflow && columns == 1 && !text.is_ascii() && text.chars().count() == 1;
        let (left, right) = if fit_outline {
            ([outline[0], outline[1]], [outline[2], outline[3]])
        } else {
            (
                [left[0].min(measured[0]), left[1].min(measured[1])],
                [right[0].max(measured[2]), right[1].max(measured[3])],
            )
        };
        // Give naturally oversized outlines a margin. When only the synthetic
        // stroke reaches the boundary, keep the glyph's apparent size.
        let margin = if natural_overflow {
            1.15_f32.min(size[0].min(size[1]) * 0.25)
        } else {
            0.0
        };
        let scale = (0..2).fold(1.0_f32, |scale, axis| {
            scale.min((size[axis] - 2.0 * margin) / (right[axis] - left[axis]).max(1.0))
        });
        let offset = std::array::from_fn(|axis| {
            let first = margin - left[axis] * scale;
            let last = size[axis] - margin - right[axis] * scale;
            (size[axis] * (1.0 - scale) * 0.5).clamp(first, last.max(first))
        });
        if fit_outline {
            let impression = (stroke > 0.0).then(|| {
                // Keep the regular outline and its clearance. Constrain only
                // the additional impression that gives the glyph its weight.
                let distance = style.size * scale / 22.0;
                let right = offset[0] + right[0] * scale;
                let top = offset[1] + left[1] * scale;
                [
                    distance.min((size[0] - right - 1.0).max(0.0)),
                    -distance.min((top - 1.5).max(0.0)),
                ]
            });
            return Some(CellFit {
                style,
                offset,
                raster: CellRaster::FittedOutline { scale, impression },
            });
        }
        style.size *= scale;
        style.line_height *= scale;
        style.tracking *= scale;
        stroke *= scale;
        Some(CellFit {
            style,
            offset,
            raster: CellRaster::Glyph { stroke },
        })
    }
}

static NERD_FAMILIES: OnceLock<Vec<String>> = OnceLock::new();

fn with_nerd_families(mono: &str) -> String {
    // Rune does not guess system fallbacks for private-use code points.
    // Keep the configured stack first and opt icon cells into installed Nerd faces.
    // The installed set only changes when fonts are installed, so build the
    // sorted list once instead of on every DPI or resize change.
    let families = NERD_FAMILIES.get_or_init(|| {
        let mut families: Vec<_> = rune::text::installed_families()
            .iter()
            .map(rune::text::InstalledFamily::name)
            .filter(|family| {
                family.contains("Nerd Font")
                    || [" NFM", " NFP", " NF"]
                        .iter()
                        .any(|suffix| family.ends_with(suffix))
            })
            .map(str::to_owned)
            .collect();
        families.sort_unstable_by(|a, b| {
            let priority = |family: &str| {
                if family == "Symbols Nerd Font Mono" {
                    0
                } else if family.ends_with("Nerd Font Mono") || family.ends_with(" NFM") {
                    1
                } else {
                    2
                }
            };
            (priority(a), a).cmp(&(priority(b), b))
        });
        families
    });
    let mut symbols = mono.to_owned();
    for family in families {
        symbols.push_str(", ");
        symbols.push_str(family);
    }
    symbols
}

fn styled(regular: TextStyle, bold: bool, italic: bool) -> TextStyle {
    TextStyle {
        weight: if bold { 700.0 } else { 400.0 },
        italic,
        ..regular
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::text::{TextLayout, resolved_family_of};

    #[test]
    fn fit_results_are_memoized_within_a_fixed_cap() -> Result<()> {
        let mut font = RuneFont::new(96, Some("Consolas"), 12.0, false)?;
        let style = font.style(false, false);
        let mut text = TextSystem::new(&[], (&font.mono, &font.mono));
        let (first, second, larger) = lend(&mut text, || {
            let mut large_style = style;
            large_style.size *= 1.5;
            (
                font.fit("W", 1, style, false),
                font.fit("W", 1, style, false),
                font.fit("W", 1, large_style, false),
            )
        });
        assert!(first == second);
        assert!(larger != first);
        assert_eq!(font.fits.borrow().len(), 1);

        font.set_synthetic_bold(true);
        assert!(font.fits.borrow().is_empty());

        let dummy = CellFit {
            style,
            offset: [0.; 2],
            raster: CellRaster::Glyph { stroke: 0. },
        };
        for index in 0..FIT_CACHE_CAP + 16 {
            font.memoize(
                (format!("glyph{index}").into(), 1, false, false),
                style,
                Some(dummy.clone()),
            );
        }
        assert_eq!(font.fits.borrow().len(), FIT_CACHE_CAP);
        let fits = font.fits.borrow();
        assert!(!fits.contains(&("glyph0".into(), 1, false, false)));
        assert!(!fits.contains(&("glyph15".into(), 1, false, false)));
        assert!(fits.contains(&("glyph16".into(), 1, false, false)));
        assert!(fits.contains(&(
            format!("glyph{}", FIT_CACHE_CAP + 15).into(),
            1,
            false,
            false
        )));
        drop(fits);
        Ok(())
    }

    #[test]
    fn ascii_at_cell_edge_uses_the_original_font_metrics() -> Result<()> {
        let mut font = RuneFont::new(96, Some("Consolas"), 12.0, true)?;
        // A narrow allocation forces the wide letter against the cell clip.
        font.cell.0 -= 1;
        let style = font.style(true, false);
        let mut text = TextSystem::new(&[], (&font.mono, &font.mono));
        let fit = lend(&mut text, || {
            let [x, _, width, _] = ink("W", style).unwrap().bounds;
            assert!(x + width > font.cell.0 as f32);
            font.fit("W", 1, style, true).unwrap()
        });
        assert_eq!(fit.style, style);
        assert_eq!(fit.offset, [0.; 2]);
        assert!(matches!(fit.raster, CellRaster::Glyph { stroke } if stroke == style.size / 48.));
        Ok(())
    }

    #[test]
    fn configured_face_measured_in_device_pixels() -> Result<()> {
        let base = RuneFont::new(96, Some("Consolas"), 12.0, false)?;
        let scaled = RuneFont::new(144, Some("Consolas"), 12.0, false)?;
        assert_eq!(base.style(false, false).size, 16.0);
        assert_eq!(scaled.style(false, false).size, 24.0);
        assert_eq!(scaled.dpi(), 144);
        assert_eq!(base.cell_size(), (9, 22));
        assert_eq!(scaled.cell_size(), (13, 33));
        let mut text = TextSystem::new(&[], (&scaled.mono, &scaled.mono));
        let line = text.layout_rich(&"M".repeat(80), &[], scaled.style(false, false), 1.0, None);
        let (width, height) = scaled.cell_size();
        assert!((line.full_width() - 80.0 * width as f32).abs() < 0.0625);
        assert_eq!(line.height(), height as f32);
        assert_eq!(
            resolved_family_of(&TextLayout::Single(line)).as_deref(),
            Some("Consolas")
        );
        assert!(!scaled.needs_positioned_cell(false, false));
        Ok(())
    }

    #[test]
    #[ignore = "requires the UDEV Gothic 35NFLG and MS Gothic audit fonts"]
    fn terminal_baselines_keep_cell_metrics_and_top_edges() -> Result<()> {
        for (family, dpi, expected, baseline) in [
            ("UDEV Gothic 35NFLG", 96, (9, 18), 15.),
            ("UDEV Gothic 35NFLG", 144, (13, 26), 21.),
            ("MS Gothic", 96, (7, 15), 13.),
        ] {
            let font = RuneFont::new(dpi, Some(family), 11.0, true)?;
            let mut text = TextSystem::new(&[], (&font.mono, &font.mono));
            let layout = text.layout_rich("M", &[], font.style(false, false), 1.0, None);
            assert_eq!(
                layout.lines().next().unwrap().metrics().baseline,
                baseline,
                "{family} at {dpi} DPI"
            );
            assert_eq!(
                resolved_family_of(&TextLayout::Single(layout)).as_deref(),
                Some(family)
            );
            assert_eq!(font.cell_size(), expected, "{dpi} DPI");
        }
        Ok(())
    }

    #[test]
    fn missing_family_uses_same_metrics_as_default() -> Result<()> {
        let default = RuneFont::new(96, None, 11.0, false)?;
        let missing = RuneFont::new(96, Some("Laztty Family Missing From Windows"), 11.0, false)?;
        assert_eq!(missing.cell_size(), default.cell_size());
        assert_eq!(missing.style(false, false), default.style(false, false));
        let proportional = RuneFont::new(96, Some("Arial"), 11.0, false)?;
        assert!(proportional.needs_positioned_cell(false, false));
        Ok(())
    }

    #[test]
    fn forced_bold_uses_regular_face_without_changing_geometry() -> Result<()> {
        let mut font = RuneFont::new(96, Some("Consolas"), 12.0, false)?;
        assert_eq!(font.style(true, true).weight, 700.0);
        let size = font.cell_size();
        let italic = font.style(false, true);
        font.set_synthetic_bold(true);
        assert_eq!(font.style(true, true), italic);
        assert_eq!(font.cell_size(), size);
        Ok(())
    }
}
