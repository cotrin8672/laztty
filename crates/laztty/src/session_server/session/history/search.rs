use crate::cell_row::write_text;
use laztty_core::{Cell, Cursor, CursorShape, Frame, HistorySearch, Rgb};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) fn append(search: &mut HistorySearch, text: &str) {
    let mut query = search.query().to_owned();
    query.extend(text.chars().filter(|c| !c.is_control()));
    if query != search.query() {
        search.set_query(query, search.kind());
    }
}

pub(super) fn backspace(search: &mut HistorySearch, count: usize) {
    let query = search.query();
    let cut = query
        .grapheme_indices(true)
        .rev()
        .nth(count - 1)
        .map_or(0, |(i, _)| i);
    search.set_query(query[..cut].to_owned(), search.kind());
}

pub(super) fn draw(search: &HistorySearch, frame: &mut Frame, foreground: Rgb, background: Rgb) {
    let cols = usize::from(frame.cols);
    let bottom = frame.cells.len() - cols;
    let mut bar = bottom;
    for (range, active) in search.visible_matches(frame) {
        if active && *range.end() >= bottom && *range.start() >= cols {
            bar = 0;
        }
        let overlapping = |part: &std::ops::RangeInclusive<usize>| {
            part.start() <= range.end() && part.end() >= range.start()
        };
        let parts: Vec<_> = frame
            .sized_text
            .iter()
            .filter(|block| {
                block
                    .spans(frame.cols, frame.rows)
                    .any(|part| overlapping(&part))
            })
            .flat_map(|block| block.spans(frame.cols, frame.rows))
            .collect();
        let default_fg = frame.default_fg;
        let default_bg = frame.default_bg;
        for range in std::iter::once(range).chain(parts) {
            for cell in &mut frame.cells_mut()[range] {
                let (fg, bg) = if active {
                    (foreground, background)
                } else {
                    (default_bg, default_fg)
                };
                cell.fg = fg;
                cell.bg = bg;
                cell.default_background = false;
            }
        }
    }
    let fg = frame.default_bg;
    let bg = frame.default_fg;
    let bar_row = (bar / cols) as i32;
    for block in &mut frame.sized_text {
        block
            .clips
            .retain(|clip| block.origin[1] + i32::from(clip.offset[1]) != bar_row);
    }
    frame.sized_text.retain(|block| !block.clips.is_empty());
    let cells = &mut frame.cells_mut()[bar..bar + cols];
    cells.fill(Cell::blank(fg, bg, false));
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
    write_text(cells, &label, |_| {});
    let col = (prefix.len() + width).min(cols - 1) as u16;
    let row = (bar / cols) as u16;
    frame.input_position = Some((col, row));
    frame.cursor = Some(Cursor {
        col,
        row,
        shape: CursorShape::Beam,
        blinking: false,
    });
    frame.extra_cursors.clear();
    frame.cursor_fg = fg;
    frame.cursor_border = fg;
}
