use laztty_core::{Cell, Cursor, CursorShape, Frame, HistorySearch, Rgb};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn append(search: &mut HistorySearch, text: &str) {
    let mut query = search.query().to_owned();
    query.extend(text.chars().filter(|c| !c.is_control()));
    if query != search.query() {
        search.set_query(query, search.kind());
    }
}

pub fn backspace(search: &mut HistorySearch, count: usize) {
    let query = search.query();
    let cut = query
        .grapheme_indices(true)
        .rev()
        .nth(count - 1)
        .map_or(0, |(i, _)| i);
    search.set_query(query[..cut].to_owned(), search.kind());
}

pub fn draw(search: &HistorySearch, frame: &mut Frame, foreground: Rgb, background: Rgb) {
    let cols = usize::from(frame.cols);
    let bottom = frame.cells.len() - cols;
    let mut bar = bottom;
    for (range, active) in search.visible_matches(frame) {
        if active && *range.end() >= bottom && *range.start() >= cols {
            bar = 0;
        }
        for cell in &mut frame.cells[range] {
            let (fg, bg) = if active {
                (foreground, background)
            } else {
                (frame.default_bg, frame.default_fg)
            };
            cell.fg = fg;
            cell.bg = bg;
            cell.default_background = false;
        }
    }
    let fg = frame.default_bg;
    let bg = frame.default_fg;
    let cells = &mut frame.cells[bar..bar + cols];
    cells.fill(Cell {
        text: String::new(),
        fg,
        bg,
        default_background: false,
        bold: false,
        italic: false,
        underline: false,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    });
    let prefix = if cols >= 12 { "Search: " } else { "/" };
    let available = cols.saturating_sub(prefix.len() + 1);
    let mut width = 0;
    let mut start = search.query().len();
    for (i, g) in search.query().grapheme_indices(true).rev() {
        let w = g.width().clamp(1, 2);
        if width + w > available {
            break;
        }
        width += w;
        start = i;
    }
    let query = &search.query()[start..];
    let status = if search.invalid() {
        "invalid regex".to_owned()
    } else {
        format!(
            "{}/{} matches. {}",
            search.number(),
            search.count(),
            search.kind().label()
        )
    };
    let label = format!("{prefix}{query} ({status})");
    let mut pos = 0;
    for glyph in label.graphemes(true) {
        let w = glyph.width().clamp(1, 2);
        if pos + w > cols {
            break;
        }
        cells[pos].text.push_str(glyph);
        cells[pos].wide = w == 2;
        if w == 2 {
            cells[pos + 1].wide_spacer = true;
        }
        pos += w;
    }
    let col = (prefix.len() + width).min(cols - 1) as u16;
    let row = (bar / cols) as u16;
    frame.input_position = Some((col, row));
    frame.cursor = Some(Cursor {
        col,
        row,
        shape: CursorShape::Beam,
        blinking: false,
    });
    frame.cursor_fg = fg;
    frame.cursor_border = fg;
}
