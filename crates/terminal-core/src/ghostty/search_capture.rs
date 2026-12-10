#![forbid(unsafe_code)]

use super::{
    Terminal,
    history::{TextGlyph, TextHistory, TextRow},
};
use laztty_ghostty::CellWidth;
use std::ops::Range;

mod kitty_guard;
pub(super) use kitty_guard::KittyApcPrefix;

pub(crate) enum SearchCapture {
    Snapshot(Snapshot),
    Rendered(TextHistory),
}

impl Terminal {
    pub(crate) fn search_capture(&mut self) -> Option<SearchCapture> {
        let scrollback = self.history_rows();
        let (cols, rows) = self.grid_size();
        // The snapshot includes both screens and can serialize an unfinished
        // Kitty transfer even at VT ground, before image memory is reported.
        // Retain any uncertainty about partial transfers until a full reset.
        if scrollback >= u32::from(rows)
            && !self.alternate()
            && !self.used_text_sizing()
            && !self.kitty_apc.may_have_partial_image()
            && self.at_ground()
            && let Some(snapshot) = Snapshot::capture(self, cols, rows, scrollback)
        {
            return Some(SearchCapture::Snapshot(snapshot));
        }
        self.text_history().map(SearchCapture::Rendered)
    }

    pub(crate) fn reset_search_capture_after_ris(&mut self) {
        // The observer isolated RIS's final byte and collected prior events.
        // Ghostty has destroyed both screens' graphics state at this point.
        if self.native.reset_event_pending() {
            self.kitty_apc = KittyApcPrefix::default();
        }
    }
}

pub(crate) struct SearchRow<'a>(RowSource<'a>);

enum RowSource<'a> {
    Snapshot(&'a Snapshot, &'a SnapshotRow),
    Rendered(TextRow<'a>),
}

impl SearchCapture {
    pub(crate) fn geometry(&self) -> (u16, u16, u32) {
        match self {
            Self::Snapshot(snapshot) => (snapshot.cols, snapshot.rows, snapshot.scrollback),
            Self::Rendered(history) => (history.cols, history.rows, history.scrollback),
        }
    }

    pub(crate) fn visit_rows(&self, mut visit: impl FnMut(SearchRow<'_>)) {
        match self {
            Self::Snapshot(snapshot) => {
                for row in &snapshot.grid {
                    visit(SearchRow(RowSource::Snapshot(snapshot, row)));
                }
            }
            Self::Rendered(history) => {
                for row in history.lines() {
                    visit(SearchRow(RowSource::Rendered(row)));
                }
            }
        }
    }

    pub(crate) fn text_for_hit(&self, (first, last): (i64, i64)) -> String {
        let snapshot = match self {
            Self::Snapshot(snapshot) => snapshot,
            Self::Rendered(history) => return history.text_for_hit((first, last)),
        };
        let width = i64::from(snapshot.cols);
        let scrollback = i64::from(snapshot.scrollback);
        let mut text = String::new();
        for y in first.div_euclid(width)..=last.div_euclid(width) {
            let Some(row) = usize::try_from(y + scrollback)
                .ok()
                .and_then(|y| snapshot.grid.get(y))
            else {
                break;
            };
            SearchRow(RowSource::Snapshot(snapshot, row)).visit_cells(true, |col, cell| {
                let index = y * width + col as i64;
                if (first..=last).contains(&index) && !cell.spacer() {
                    cell.append_to(&mut text);
                }
            });
        }
        text
    }
}

impl<'a> SearchRow<'a> {
    pub(crate) fn ascii_text(&self) -> Option<&'a str> {
        let RowSource::Snapshot(snapshot, row) = &self.0 else {
            return None;
        };
        if row.cell_bytes != 1 || !row.graphemes.is_empty() {
            return None;
        }
        let bytes = &snapshot.bytes[row.cells.clone()];
        // One-byte snapshot cells are narrow, unstyled codepoints. Zero
        // cells need the ordinary projection to spaces or trailing padding.
        if !bytes.is_ascii() || bytes.contains(&0) {
            return None;
        }
        std::str::from_utf8(bytes).ok()
    }

    pub(crate) fn wraps(&self) -> bool {
        match &self.0 {
            RowSource::Snapshot(_, row) => row.wrap,
            RowSource::Rendered(row) => row.wrap,
        }
    }

    pub(crate) fn visit_cells(self, continues: bool, mut visit: impl FnMut(usize, TextGlyph<'a>)) {
        match self.0 {
            RowSource::Snapshot(snapshot, row) => {
                let bytes = &snapshot.bytes[row.cells.clone()];
                let cells = bytes.chunks_exact(row.cell_bytes);
                let count = cells.len();
                let invisible = &snapshot.invisible[row.styles];
                let mut clusters = row.graphemes.iter().peekable();
                for (col, encoded) in cells.enumerate() {
                    let (base, style, width) = decode_cell(encoded);
                    let hidden = invisible.get(style).copied().unwrap_or(false);
                    let cluster = clusters
                        .next_if(|(x, _)| usize::from(*x) == col)
                        .map(|(_, text)| text.as_ref());
                    visit(col, TextGlyph::captured(base, width, hidden, cluster));
                }
                if continues {
                    for col in count..usize::from(snapshot.cols) {
                        visit(col, TextGlyph::captured(0, CellWidth::Narrow, false, None));
                    }
                }
            }
            RowSource::Rendered(row) => {
                for (col, cell) in row.search_cells(continues).enumerate() {
                    visit(col, cell);
                }
            }
        }
    }
}

pub(crate) struct Snapshot {
    bytes: Vec<u8>,
    grid: Vec<SnapshotRow>,
    invisible: Vec<Vec<bool>>,
    cols: u16,
    rows: u16,
    scrollback: u32,
}

struct SnapshotRow {
    cells: Range<usize>,
    cell_bytes: usize,
    styles: usize,
    wrap: bool,
    graphemes: Vec<(u16, Box<str>)>,
}

impl Snapshot {
    fn capture(terminal: &mut Terminal, cols: u16, rows: u16, scrollback: u32) -> Option<Self> {
        let total = usize::from(rows) + scrollback as usize;
        let expected = (usize::from(cols).saturating_mul(total)).saturating_mul(5);
        let bytes = terminal.native.capture_snapshot(expected)?;
        let mut snapshot = Self {
            bytes,
            cols,
            rows,
            scrollback,
            grid: Vec::with_capacity(total),
            invisible: Vec::new(),
        };
        for range in primary_pages(&snapshot.bytes)? {
            let (mut page, styles) =
                snapshot_page(&snapshot.bytes, range, cols, snapshot.invisible.len())?;
            snapshot.grid.append(&mut page);
            snapshot.invisible.push(styles);
            if snapshot.grid.len() > total {
                return None;
            }
        }
        (snapshot.grid.len() == total).then_some(snapshot)
    }
}

// Read only the common PAGE variants in Ghostty's published snapshot v1 format.
// https://github.com/ghostty-org/ghostty/blob/573c4a21e02311ae87844af26b6a7a179f82858e/src/terminal/snapshot/snapshot.ksy
fn primary_pages(bytes: &[u8]) -> Option<Vec<Range<usize>>> {
    let mut records = Reader::new(bytes);
    if records.take(10)? != b"GHOSTSNP\x01\x00" {
        return None;
    }
    let mut primary = false;
    let mut history = Vec::new();
    let mut visible = Vec::new();
    let mut ready = false;
    loop {
        let tag = records.u16()?;
        let len = records.u32()? as usize;
        records.take(4)?; // Native records are created in this call, including their CRC32C.
        let start = records.offset;
        let payload = records.take(len)?;
        match tag {
            1 if !ready => {} // Terminal-wide settings don't change serialized cells.
            2 | 4 if (tag == 4) == ready => {
                let key = Reader::new(payload).u16()?;
                if key > 1 {
                    return None;
                }
                primary = key == 0;
            }
            3 => {
                if primary {
                    let pages = if ready { &mut history } else { &mut visible };
                    pages.push(start..records.offset);
                }
            }
            5 if !ready && payload.is_empty() => {
                ready = true;
                primary = false;
            }
            6 if ready && payload.is_empty() && records.remaining().is_empty() => break,
            7 if !ready && payload.is_empty() => {}
            _ => return None,
        }
    }
    history.reverse(); // History PAGE records are newest first.
    history.extend(visible);
    Some(history)
}

fn snapshot_page(
    bytes: &[u8],
    range: Range<usize>,
    cols: u16,
    style_index: usize,
) -> Option<(Vec<SnapshotRow>, Vec<bool>)> {
    let mut page = Reader::new(bytes.get(range.clone())?);
    if page.u16()? != cols {
        return None;
    }
    let rows = usize::from(page.u16()?);
    let styles = usize::from(page.u16()?);
    let hyperlinks = page.u16()?;
    if rows == 0 {
        return None;
    }
    page.take(12)?; // Page capacities do not affect the encoded cells.
    let mut invisible = vec![false; styles + 1];
    for _ in 0..styles {
        let id = usize::from(page.u16()?);
        page.take(12)?; // Three serialized style colors.
        let flags = page.u16()?;
        if id == 0 || flags & 0xf800 != 0 || ((flags >> 8) & 7) > 5 || page.u16()? != 0 {
            return None;
        }
        if invisible.len() <= id {
            invisible.resize(id + 1, false);
        }
        invisible[id] = flags & (1 << 5) != 0;
    }
    // Hyperlinks decorate existing cells. Their IDs and URIs aren't search text.
    for _ in 0..hyperlinks {
        if page.u16()? == 0 {
            return None;
        }
        match page.take(1)?[0] {
            1 => {
                page.u32()?;
            }
            2 => {
                page.bytes()?;
            }
            _ => return None,
        }
        page.bytes()?;
    }
    let mut grid = Vec::with_capacity(rows);
    for _ in 0..rows {
        let flags = page.take(1)?[0];
        let count = page.u16()?;
        if flags & 0xc0 != 0 || ((flags >> 2) & 3) > 2 || count > cols {
            return None;
        }
        let cell_bytes = 1 << ((flags >> 4) & 3);
        let start = range.start + page.offset;
        page.take(usize::from(count) * cell_bytes)?;
        grid.push(SnapshotRow {
            cells: start..range.start + page.offset,
            cell_bytes,
            styles: style_index,
            wrap: flags & 1 != 0,
            graphemes: Vec::new(),
        });
    }
    let clusters = page.u32()? as usize;
    if clusters > rows * usize::from(cols) {
        return None;
    }
    for _ in 0..clusters {
        let row = grid.get_mut(usize::from(page.u16()?))?;
        let col = page.u16()?;
        let count = usize::from(page.u16()?);
        if count == 0 {
            return None;
        }
        let mut suffix = Reader::new(page.take(count * 4)?);
        let start = usize::from(col) * row.cell_bytes;
        let cells = &bytes[row.cells.clone()];
        let (base, style, width) = decode_cell(cells.get(start..start + row.cell_bytes)?);
        if base == 0 || matches!(width, CellWidth::SpacerHead | CellWidth::SpacerTail) {
            return None;
        }
        if !invisible.get(style).copied().unwrap_or(false) {
            let mut text = String::new();
            text.push(char::from_u32(base)?);
            for _ in 0..count {
                text.push(char::from_u32(suffix.u32()?)?);
            }
            row.graphemes.push((col, text.into_boxed_str()));
        }
    }
    if clusters != 0 {
        for row in &mut grid {
            row.graphemes.sort_unstable_by_key(|(col, _)| *col);
        }
    }
    if !page.remaining().is_empty() {
        return None;
    }
    Some((grid, invisible))
}

fn decode_cell(bytes: &[u8]) -> (u32, usize, CellWidth) {
    let raw = match bytes {
        [x] => return (u32::from(*x), 0, CellWidth::Narrow),
        [x, y] => {
            return (
                u32::from(u16::from_le_bytes([*x, *y])),
                0,
                CellWidth::Narrow,
            );
        }
        [a, b, c, d] => u64::from(u32::from_le_bytes([*a, *b, *c, *d])),
        [a, b, c, d, e, f, g, h] => u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]),
        _ => unreachable!("snapshot rows contain fixed-width cells"),
    };
    // These are the serialized v1 fields, independent of the native cell layout.
    let base = if raw & 3 < 2 {
        ((raw >> 2) & 0x00ff_ffff) as u32
    } else {
        0
    };
    let style = ((raw >> 26) & 0xffff) as usize;
    let width = match (raw >> 42) & 3 {
        0 => CellWidth::Narrow,
        1 => CellWidth::Wide,
        2 => CellWidth::SpacerTail,
        _ => CellWidth::SpacerHead,
    };
    (base, style, width)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let bytes = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(bytes)
    }

    fn remaining(&self) -> &[u8] {
        &self.bytes[self.offset..]
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scroll, Size};

    #[test]
    fn snapshot_history_preserves_physical_rows_and_search_glyphs() {
        let mut terminal = Terminal::new(Size::new(120, 5).unwrap()).unwrap();
        // Force both sides of the current viewport and multiple native pages.
        for line in 0..2_000 {
            terminal.write(format!("history {line}\r\n").as_bytes());
        }
        // Wide head at the right edge and soft wrap.
        terminal.write(format!("{}界d\r\n", "x".repeat(119)).as_bytes());
        terminal.write(
            concat!(
                "\x1b[8mA\u{301}B\x1b[28m e\u{301}\r\n",
                "\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\\r\n",
                "\x1b]8;id=label;https://example.test\x1b\\界\x1b]8;;\x1b\\\r\n",
                "\x1b[41m\x1b[K\x1b[0m\r\n",
            )
            .as_bytes(),
        );
        for _ in 0..12 {
            terminal.write(b"after mixed\r\n");
        }
        terminal.scroll(Scroll::Delta(22));

        let compact = terminal.search_capture().unwrap();
        let SearchCapture::Snapshot(snapshot) = &compact else {
            panic!("expected long ground-state scrollback to use the snapshot");
        };
        assert!(
            snapshot.invisible.len() >= 3,
            "expected multiple history pages"
        );
        let rendered = SearchCapture::Rendered(terminal.text_history().unwrap());
        assert_eq!(compact.geometry(), rendered.geometry());
        type Cell = (CellWidth, bool, bool, String);
        type Row = (bool, Vec<Cell>);
        fn collect(history: &SearchCapture) -> Vec<Row> {
            let mut rows = Vec::new();
            history.visit_rows(|row| {
                let mut cells = Vec::new();
                let wraps = row.wraps();
                row.visit_cells(true, |_, glyph| {
                    let mut text = String::new();
                    glyph.append_to(&mut text);
                    cells.push((glyph.width, glyph.hidden, glyph.occupied(), text));
                });
                rows.push((wraps, cells));
            });
            rows
        }
        let compact_rows = collect(&compact);
        assert!(compact_rows.iter().any(|(wrap, _)| *wrap));
        let rendered_rows = collect(&rendered);
        assert_eq!(compact_rows.len(), rendered_rows.len());
        for (y, (compact, rendered)) in compact_rows.iter().zip(rendered_rows).enumerate() {
            assert_eq!(compact, &rendered, "history row {y}");
        }
        let (cols, rows, scrollback) = compact.geometry();
        let all = (
            -i64::from(scrollback) * i64::from(cols),
            i64::from(rows) * i64::from(cols) - 1,
        );
        let text = compact.text_for_hit(all);
        assert!(
            text == rendered.text_for_hit(all),
            "full search text differed"
        );
        assert!(text.contains("   e\u{301}"));
        assert!(!text.contains("A\u{301}"));
    }

    #[test]
    fn partial_csi_uses_render_capture_and_can_resume() {
        let mut terminal = Terminal::new(Size::new(10, 3).unwrap()).unwrap();
        terminal.write(b"A\r\nB\r\nC\r\nD\r\nE\r\nF\r\n");
        assert!(matches!(
            terminal.search_capture(),
            Some(SearchCapture::Snapshot(_))
        ));
        terminal.write(b"\x1b[");
        assert!(!terminal.at_ground());
        assert!(matches!(
            terminal.search_capture(),
            Some(SearchCapture::Rendered(_))
        ));
        terminal.write(b"31mG");
        assert!(matches!(
            terminal.search_capture(),
            Some(SearchCapture::Snapshot(_))
        ));
    }
}
