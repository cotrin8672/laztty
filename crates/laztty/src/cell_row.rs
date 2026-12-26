use laztty_terminal_api::{Cell, SmolStr};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
