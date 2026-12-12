use crate::{Rgb, UnderlineStyle};
use libghostty_vt::{
    render,
    style::{self, StyleColor, Underline},
};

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

    pub fn underline_color(&self, colors: &RenderColors) -> Option<Rgb> {
        resolve_color(self.0.underline_color, colors)
    }
}

fn resolve_color(color: StyleColor, colors: &RenderColors) -> Option<Rgb> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(colors.palette(index.0)),
        StyleColor::Rgb(color) => Some(Rgb::from_native(color)),
    }
}

pub struct RenderColors(pub(crate) render::Colors);

impl RenderColors {
    pub fn foreground(&self) -> Rgb {
        Rgb::from_native(self.0.foreground)
    }
    pub fn background(&self) -> Rgb {
        Rgb::from_native(self.0.background)
    }
    pub fn cursor(&self) -> Option<Rgb> {
        self.0.cursor.map(Rgb::from_native)
    }
    pub fn palette(&self, index: u8) -> Rgb {
        Rgb::from_native(self.0.palette[usize::from(index)])
    }
}
