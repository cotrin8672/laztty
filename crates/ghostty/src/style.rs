use crate::{Rgb, UnderlineStyle};
use libghostty_vt::{
    color::Rgb as NativeRgb,
    render,
    style::{self, StyleColor, Underline},
};

pub(crate) fn native_rgb(Rgb { r, g, b }: Rgb) -> NativeRgb {
    NativeRgb { r, g, b }
}

pub(crate) fn display_rgb(NativeRgb { r, g, b }: NativeRgb) -> Rgb {
    Rgb { r, g, b }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellWidth {
    Narrow,
    Wide,
    SpacerHead,
    SpacerTail,
}

#[derive(Clone, Copy, Default)]
pub struct Style(pub(crate) style::Style);

impl Style {
    #[inline]
    pub fn bold(&self) -> bool {
        self.0.bold
    }
    #[inline]
    pub fn italic(&self) -> bool {
        self.0.italic
    }
    #[inline]
    pub fn faint(&self) -> bool {
        self.0.faint
    }
    #[inline]
    pub fn inverse(&self) -> bool {
        self.0.inverse
    }
    #[inline]
    pub fn invisible(&self) -> bool {
        self.0.invisible
    }
    #[inline]
    pub fn strikethrough(&self) -> bool {
        self.0.strikethrough
    }

    pub fn underline(&self) -> Option<UnderlineStyle> {
        Some(match self.0.underline {
            Underline::Single => UnderlineStyle::Single,
            Underline::Double => UnderlineStyle::Double,
            Underline::Curly => UnderlineStyle::Curly,
            Underline::Dotted => UnderlineStyle::Dotted,
            Underline::Dashed => UnderlineStyle::Dashed,
            _ => return None,
        })
    }

    pub fn foreground_color(&self, colors: &RenderColors) -> Rgb {
        resolve_color(self.0.fg_color, colors).unwrap_or_else(|| colors.foreground())
    }

    pub fn background_color(&self, colors: &RenderColors) -> Option<Rgb> {
        resolve_color(self.0.bg_color, colors)
    }

    /// Kitty-style content and placement IDs use the color codes, not the
    /// rendered colors. A palette value denotes the index even after OSC 4.
    pub fn placeholder_colors(&self) -> (u32, u32) {
        (color_id(self.0.fg_color), color_id(self.0.underline_color))
    }

    pub fn underline_color(&self, colors: &RenderColors) -> Option<Rgb> {
        resolve_color(self.0.underline_color, colors)
    }
}

fn color_id(color: StyleColor) -> u32 {
    match color {
        StyleColor::None => 0,
        StyleColor::Palette(index) => u32::from(index.0),
        StyleColor::Rgb(NativeRgb { r, g, b }) => u32::from_be_bytes([0, r, g, b]),
    }
}

fn resolve_color(color: StyleColor, colors: &RenderColors) -> Option<Rgb> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(colors.palette(index.0)),
        StyleColor::Rgb(color) => Some(display_rgb(color)),
    }
}

pub struct RenderColors(pub(crate) render::Colors);

impl RenderColors {
    pub fn foreground(&self) -> Rgb {
        display_rgb(self.0.foreground)
    }
    pub fn background(&self) -> Rgb {
        display_rgb(self.0.background)
    }
    pub fn cursor(&self) -> Option<Rgb> {
        self.0.cursor.map(display_rgb)
    }
    pub fn palette(&self, index: u8) -> Rgb {
        display_rgb(self.0.palette[usize::from(index)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_ids_use_palette_indexes_and_rgb_bytes() {
        let style = Style(style::Style {
            fg_color: StyleColor::Palette(libghostty_vt::color::PaletteIndex(42)),
            underline_color: StyleColor::Rgb(NativeRgb {
                r: 0x12,
                g: 0x34,
                b: 0x56,
            }),
            ..Default::default()
        });
        assert!(style.underline().is_none());
        assert_eq!(style.placeholder_colors(), (42, 0x12_3456));
    }
}

impl RenderColors {
    /// A 256-color palette whose cube (16–231) and gray ramp (232–255) are
    /// interpolated from the 16 base colors and the default colors, as Ghostty's
    /// `palette-generate` does. The cube runs from dark to light even for light
    /// themes, as programs that pick cube colors by index expect.
    pub fn generated_palette(base: &[Rgb; 16], background: Rgb, foreground: Rgb) -> [Rgb; 256] {
        let mut full = libghostty_vt::color::Palette::default();
        for (slot, color) in full.0.iter_mut().zip(base) {
            *slot = native_rgb(*color);
        }
        let generated = libghostty_vt::color::Palette::generate(
            Some(&full),
            None,
            native_rgb(background),
            native_rgb(foreground),
            false,
        );
        generated.0.map(display_rgb)
    }
}

#[cfg(test)]
mod generated_palette_tests {
    use super::*;

    fn rgb(n: u32) -> Rgb {
        Rgb {
            r: (n >> 16) as u8,
            g: (n >> 8) as u8,
            b: n as u8,
        }
    }

    fn luma(c: Rgb) -> u32 {
        299 * u32::from(c.r) + 587 * u32::from(c.g) + 114 * u32::from(c.b)
    }

    fn base() -> [Rgb; 16] {
        std::array::from_fn(|i| rgb(0x102030 + 0x050505 * i as u32))
    }

    #[test]
    fn base_colors_are_kept_and_the_cube_spans_the_default_colors() {
        for (background, foreground) in [
            (rgb(0x1e1e2e), rgb(0xcdd6f4)),
            (rgb(0xeff1f5), rgb(0x4c4f69)),
        ] {
            let palette = RenderColors::generated_palette(&base(), background, foreground);
            assert_eq!(palette[..16], base());
            let (dark, light) = if luma(background) < luma(foreground) {
                (background, foreground)
            } else {
                (foreground, background)
            };
            // The cube runs from the darker default color to the lighter one.
            assert_eq!(palette[16], dark);
            assert_eq!(palette[231], light);
            // The gray ramp gets lighter step by step, inside the two ends.
            let ramp: Vec<u32> = palette[232..].iter().map(|c| luma(*c)).collect();
            assert!(ramp.windows(2).all(|w| w[0] <= w[1]), "{ramp:?}");
            assert!(luma(dark) <= ramp[0] && ramp[23] <= luma(light));
        }
    }

    #[test]
    fn generated_cube_differs_from_the_xterm_cube() {
        let palette = RenderColors::generated_palette(&base(), rgb(0x1e1e2e), rgb(0xcdd6f4));
        // xterm's index 16 is pure black; the generated one is the background.
        assert_ne!(palette[16], rgb(0x000000));
    }
}
