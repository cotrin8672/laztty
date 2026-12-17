use laztty_terminal_api::{Cell, Rgb, SmolStr};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn blank(fg: Rgb, bg: Rgb, default_background: bool) -> Cell {
    Cell {
        text: SmolStr::default(),
        fg,
        bg,
        default_background,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    }
}

// Each glyph occupies one or two cells, and a row never ends with half a glyph.
pub fn write_text(cells: &mut [Cell], text: &str, mut style: impl FnMut(&mut [Cell])) -> usize {
    let mut pos = 0;
    for glyph in text.graphemes(true) {
        let width = glyph.width().clamp(1, 2);
        let Some(span) = cells.get_mut(pos..pos + width) else {
            break;
        };
        set_glyph(span, glyph);
        style(span);
        pos += width;
    }
    pos
}

fn set_glyph(span: &mut [Cell], glyph: &str) {
    span[0].text = SmolStr::new(glyph);
    span[0].wide = span.len() == 2;
    if let Some(spacer) = span.get_mut(1) {
        spacer.wide_spacer = true;
    }
}

#[cfg(feature = "client")]
pub struct Row {
    pub cells: Vec<Cell>,
    pub pos: usize,
}

#[cfg(feature = "client")]
impl Row {
    pub fn push(&mut self, text: &str, fg: Rgb, bg: Rgb, bold: bool) {
        self.pos += write_text(&mut self.cells[self.pos..], text, |span| {
            paint(span, fg, bg, bold)
        });
    }
}

#[cfg(feature = "client")]
fn paint(span: &mut [Cell], fg: Rgb, bg: Rgb, bold: bool) {
    span[0].fg = fg;
    span[0].bold = bold;
    for cell in span {
        cell.bg = bg;
    }
}
