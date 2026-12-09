use crate::{Rgb, UnderlineStyle, vt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellWidth {
    Narrow,
    Wide,
    SpacerHead,
    SpacerTail,
}

#[derive(Default)]
pub struct Style(pub(super) vt::Style);

impl Style {
    #[inline]
    pub fn bold(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_BOLD != 0
    }

    #[inline]
    pub fn italic(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_ITALIC != 0
    }

    #[inline]
    pub fn faint(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_FAINT != 0
    }

    #[inline]
    pub fn inverse(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_INVERSE != 0
    }

    #[inline]
    pub fn invisible(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_INVISIBLE != 0
    }

    #[inline]
    pub fn strikethrough(&self) -> bool {
        self.0.flags & vt::STYLE_FLAG_STRIKETHROUGH != 0
    }

    pub fn underline(&self) -> Option<UnderlineStyle> {
        let value = u32::from(self.0.flags & vt::STYLE_UNDERLINE_MASK) >> vt::STYLE_UNDERLINE_SHIFT;
        match value {
            vt::SgrUnderline::SINGLE => Some(UnderlineStyle::Single),
            vt::SgrUnderline::DOUBLE => Some(UnderlineStyle::Double),
            vt::SgrUnderline::CURLY => Some(UnderlineStyle::Curly),
            vt::SgrUnderline::DOTTED => Some(UnderlineStyle::Dotted),
            vt::SgrUnderline::DASHED => Some(UnderlineStyle::Dashed),
            _ => None,
        }
    }

    pub fn underline_color(&self, colors: &RenderColors) -> Option<Rgb> {
        let color = self.0.underline_color;
        // SAFETY: The style tag selects the active union member.
        match color.kind() {
            vt::StyleColorTag::RGB => Some(Rgb::from_native(unsafe { color.value.rgb })),
            vt::StyleColorTag::PALETTE => {
                let index = usize::from(unsafe { color.value.palette });
                Some(Rgb::from_native(colors.0.palette[index]))
            }
            _ => None,
        }
    }
}

pub struct RenderColors(pub(super) vt::RenderStateColors);

impl RenderColors {
    #[inline]
    pub fn foreground(&self) -> Rgb {
        Rgb::from_native(self.0.foreground)
    }

    #[inline]
    pub fn background(&self) -> Rgb {
        Rgb::from_native(self.0.background)
    }

    #[inline]
    pub fn cursor(&self) -> Option<Rgb> {
        self.0
            .cursor_has_value
            .then(|| Rgb::from_native(self.0.cursor))
    }
}
