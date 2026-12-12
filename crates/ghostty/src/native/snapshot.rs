use super::NativeTerminal;
use crate::CellWidth;
use std::{
    io::{self, Write},
    ops::Range,
};

// This cap applies to the complete snapshot, including the inactive screen.
const MAX_BYTES: usize = 32 * 1024 * 1024;
const SNAPSHOT_MAGIC_V1: &[u8; 10] = b"GHOSTSNP\x01\x00";

struct SnapshotBytes {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for SnapshotBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other(
                "terminal snapshot exceeded its size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decoded primary-screen and scrollback rows backed by Ghostty's compact
/// binary snapshot v1 format (`GHOSTSNP`).
pub struct TextSnapshot {
    bytes: Vec<u8>,
    grid: Vec<SnapshotRowData>,
    invisible: Vec<Vec<bool>>,
    cols: u16,
    rows: u16,
    scrollback: u32,
}

struct SnapshotRowData {
    cells: Range<usize>,
    cell_bytes: usize,
    styles: usize,
    wrap: bool,
    graphemes: Vec<(u16, Box<str>)>,
}

/// One physical row inside a [`TextSnapshot`].
#[derive(Clone, Copy)]
pub struct TextSnapshotRow<'a> {
    snapshot: &'a TextSnapshot,
    row: &'a SnapshotRowData,
}

/// One decoded cell from a [`TextSnapshotRow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotCell<'a> {
    pub codepoint: u32,
    pub width: CellWidth,
    pub hidden: bool,
    pub cluster: Option<&'a str>,
}

impl NativeTerminal {
    /// Capture and parse the primary screen and scrollback from Ghostty's
    /// binary snapshot v1 format. Returns `None` when either screen holds
    /// resident Kitty images, the snapshot exceeds the byte cap, or the
    /// encoded records fall outside the supported text subset.
    pub fn capture_text_snapshot(&mut self) -> Option<TextSnapshot> {
        let (cols, rows) = self.grid_size();
        let scrollback = self.history_rows();
        let total = usize::from(rows) + scrollback as usize;
        let expected = (usize::from(cols).saturating_mul(total)).saturating_mul(5);
        let bytes = self.capture_snapshot_bytes(expected)?;
        TextSnapshot::parse(bytes, cols, rows, scrollback)
    }

    fn capture_snapshot_bytes(&mut self, expected: usize) -> Option<Vec<u8>> {
        let usage = self.inner.memory_usage().ok()?;
        if usage.primary.image_bytes != 0 || usage.alternate.image_bytes != 0 {
            return None;
        }
        let mut snapshot = SnapshotBytes {
            bytes: Vec::with_capacity(expected.min(MAX_BYTES)),
            limit: MAX_BYTES,
        };
        self.inner.encode_snapshot(&mut snapshot).ok()?;
        Some(snapshot.bytes)
    }
}

impl TextSnapshot {
    fn parse(bytes: Vec<u8>, cols: u16, rows: u16, scrollback: u32) -> Option<Self> {
        let total = usize::from(rows) + scrollback as usize;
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

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn scrollback(&self) -> u32 {
        self.scrollback
    }

    pub fn geometry(&self) -> (u16, u16, u32) {
        (self.cols, self.rows, self.scrollback)
    }

    pub fn page_count(&self) -> usize {
        self.invisible.len()
    }

    pub fn row(&self, index: usize) -> Option<TextSnapshotRow<'_>> {
        let row = self.grid.get(index)?;
        Some(TextSnapshotRow {
            snapshot: self,
            row,
        })
    }

    pub fn lines(&self) -> impl Iterator<Item = TextSnapshotRow<'_>> {
        self.grid.iter().map(|row| TextSnapshotRow {
            snapshot: self,
            row,
        })
    }
}

impl<'a> TextSnapshotRow<'a> {
    pub fn ascii_text(&self) -> Option<&'a str> {
        if self.row.cell_bytes != 1 || !self.row.graphemes.is_empty() {
            return None;
        }
        let bytes = &self.snapshot.bytes[self.row.cells.clone()];
        // One-byte snapshot cells are narrow, unstyled codepoints. Zero
        // cells need the ordinary projection to spaces or trailing padding.
        if !bytes.is_ascii() || bytes.contains(&0) {
            return None;
        }
        std::str::from_utf8(bytes).ok()
    }

    pub fn wraps(&self) -> bool {
        self.row.wrap
    }

    pub fn visit_cells(self, continues: bool, mut visit: impl FnMut(usize, SnapshotCell<'a>)) {
        let bytes = &self.snapshot.bytes[self.row.cells.clone()];
        let cells = bytes.chunks_exact(self.row.cell_bytes);
        let count = cells.len();
        let invisible = &self.snapshot.invisible[self.row.styles];
        let mut clusters = self.row.graphemes.iter().peekable();
        for (col, encoded) in cells.enumerate() {
            let (codepoint, style, width) = decode_cell(encoded);
            let hidden = invisible.get(style).copied().unwrap_or(false);
            let cluster = clusters
                .next_if(|(x, _)| usize::from(*x) == col)
                .map(|(_, text)| text.as_ref());
            visit(
                col,
                SnapshotCell {
                    codepoint,
                    width,
                    hidden,
                    cluster,
                },
            );
        }
        if continues {
            for col in count..usize::from(self.snapshot.cols) {
                visit(
                    col,
                    SnapshotCell {
                        codepoint: 0,
                        width: CellWidth::Narrow,
                        hidden: false,
                        cluster: None,
                    },
                );
            }
        }
    }
}

// Read only the common PAGE variants in Ghostty's published snapshot v1 format.
// https://github.com/ghostty-org/ghostty/blob/573c4a21e02311ae87844af26b6a7a179f82858e/src/terminal/snapshot/snapshot.ksy
fn primary_pages(bytes: &[u8]) -> Option<Vec<Range<usize>>> {
    let mut records = Reader(bytes);
    if records.take(SNAPSHOT_MAGIC_V1.len())? != SNAPSHOT_MAGIC_V1 {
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
        let start = bytes.len() - records.remaining().len();
        let payload = records.take(len)?;
        match tag {
            1 if !ready => {} // Terminal-wide settings don't change serialized cells.
            2 | 4 if (tag == 4) == ready => {
                let key = Reader(payload).u16()?;
                if key > 1 {
                    return None;
                }
                primary = key == 0;
            }
            3 => {
                if primary {
                    let pages = if ready { &mut history } else { &mut visible };
                    pages.push(start..start + len);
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
) -> Option<(Vec<SnapshotRowData>, Vec<bool>)> {
    let mut page = Reader(bytes.get(range.clone())?);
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
        let start = range.end - page.remaining().len();
        let cell_len = usize::from(count) * cell_bytes;
        page.take(cell_len)?;
        grid.push(SnapshotRowData {
            cells: start..start + cell_len,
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
        let mut suffix = Reader(page.take(count * 4)?);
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

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        self.0.split_off(..len)
    }

    fn remaining(&self) -> &[u8] {
        self.0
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

    #[test]
    fn bounded_writer_preserves_bytes_at_the_limit() {
        let mut output = SnapshotBytes {
            bytes: Vec::new(),
            limit: 4,
        };
        output.write_all(b"ab").unwrap();
        output.write_all(b"cd").unwrap();
        assert!(output.write_all(b"e").is_err());
        assert_eq!(output.bytes, b"abcd");
    }

    #[test]
    fn snapshot_refuses_resident_images_on_either_screen() {
        for alternate in [false, true] {
            let mut terminal = NativeTerminal::new(20, 4).unwrap();
            assert!(terminal.capture_text_snapshot().is_some());
            if alternate {
                terminal.write(b"\x1b[?47h");
            }
            terminal.write(b"\x1b_Ga=t,f=24,s=1,v=1,i=1,q=2;////\x1b\\");
            if alternate {
                terminal.write(b"\x1b[?47l");
            }
            assert!(
                terminal.capture_text_snapshot().is_none(),
                "alternate {alternate}"
            );
        }
    }

    #[test]
    fn snapshot_rejects_partial_kitty_transfer_records_until_deleted() {
        let mut terminal = NativeTerminal::new(20, 3).unwrap();
        terminal.write(b"A\r\nB\r\nC\r\nD\r\n");
        terminal.write(b"\x1b_Ga=t,f=24,s=2,v=1,i=1,m=1,q=2;AAAA\x1b\\");
        // Image memory stays zero for an unfinished transfer, so raw encoding
        // succeeds while the v1 text-page parser rejects the extra record.
        let raw = terminal.capture_snapshot_bytes(1024).unwrap();
        assert!(primary_pages(&raw).is_none());
        assert!(terminal.capture_text_snapshot().is_none());

        terminal.write(b"\x1b_Gm=0;AAAA\x1b\\\x1b_Ga=d,d=I,i=1,q=2;\x1b\\");
        assert!(terminal.capture_text_snapshot().is_some());
    }

    #[test]
    fn native_snapshot_rejects_dimension_mismatch_and_truncation() {
        let mut terminal = NativeTerminal::new(10, 3).unwrap();
        terminal.write(b"hello\r\nworld");
        let raw = terminal.capture_snapshot_bytes(1024).unwrap();
        assert!(TextSnapshot::parse(raw.clone(), 12, 3, 0).is_none());
        assert!(TextSnapshot::parse(raw[..raw.len() - 1].to_vec(), 10, 3, 0).is_none());
    }

    mod snapshot_parser {
        use super::*;

        fn push_record(out: &mut Vec<u8>, tag: u16, payload: &[u8]) {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // CRC32C placeholder
            out.extend_from_slice(payload);
        }

        fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }

        fn encode_v1_cell_u64(codepoint: u32, style: u16, width: CellWidth) -> u64 {
            let width_bits: u64 = match width {
                CellWidth::Narrow => 0,
                CellWidth::Wide => 1,
                CellWidth::SpacerTail => 2,
                CellWidth::SpacerHead => 3,
            };
            (u64::from(codepoint & 0x00ff_ffff) << 2)
                | (u64::from(style) << 26)
                | (width_bits << 42)
        }

        fn encode_ascii_page(cols: u16, lines: &[(&[u8], bool)]) -> Vec<u8> {
            let mut page = Vec::new();
            page.extend_from_slice(&cols.to_le_bytes());
            page.extend_from_slice(&(lines.len() as u16).to_le_bytes());
            page.extend_from_slice(&0u16.to_le_bytes()); // styles
            page.extend_from_slice(&0u16.to_le_bytes()); // hyperlinks
            page.extend_from_slice(&[0u8; 12]); // capacities
            for &(text, wrap) in lines {
                let flags = u8::from(wrap); // cell_bytes = 1 << 0 = 1
                page.push(flags);
                page.extend_from_slice(&(text.len() as u16).to_le_bytes());
                page.extend_from_slice(text);
            }
            page.extend_from_slice(&0u32.to_le_bytes()); // clusters
            page
        }

        #[test]
        fn rejects_invalid_headers_tags_and_truncated_records() {
            assert!(primary_pages(b"").is_none());
            assert!(primary_pages(b"GHOSTSNP\x02\x00").is_none());
            assert!(primary_pages(b"NOTAMAGIC!").is_none());
            assert!(primary_pages(SNAPSHOT_MAGIC_V1).is_none());
            assert!(TextSnapshot::parse(SNAPSHOT_MAGIC_V1.to_vec(), 10, 2, 0).is_none());

            // Unknown record tag
            let mut bad_tag = SNAPSHOT_MAGIC_V1.to_vec();
            push_record(&mut bad_tag, 99, &[]);
            assert!(primary_pages(&bad_tag).is_none());

            // Out-of-range screen key (> 1)
            let mut bad_screen = SNAPSHOT_MAGIC_V1.to_vec();
            push_record(&mut bad_screen, 2, &2u16.to_le_bytes());
            assert!(primary_pages(&bad_screen).is_none());

            // Truncated payload
            let mut truncated = SNAPSHOT_MAGIC_V1.to_vec();
            truncated.extend_from_slice(&3u16.to_le_bytes());
            truncated.extend_from_slice(&16u32.to_le_bytes());
            truncated.extend_from_slice(&0u32.to_le_bytes());
            truncated.extend_from_slice(&[0u8; 4]);
            assert!(primary_pages(&truncated).is_none());
        }

        #[test]
        fn parses_synthetic_v1_pages_in_history_then_visible_order() {
            let visible = encode_ascii_page(8, &[(b"vis0", false), (b"vis1", true)]);
            let alternate = encode_ascii_page(8, &[(b"alt!", false)]);
            let hist_newest = encode_ascii_page(8, &[(b"new0", false)]);
            let hist_older = encode_ascii_page(8, &[(b"old0", true)]);

            let mut raw = SNAPSHOT_MAGIC_V1.to_vec();
            push_record(&mut raw, 1, &[0u8; 4]); // terminal settings
            push_record(&mut raw, 7, &[]); // optional empty marker before ready
            push_record(&mut raw, 2, &0u16.to_le_bytes()); // primary visible
            push_record(&mut raw, 3, &visible);
            push_record(&mut raw, 2, &1u16.to_le_bytes()); // alternate visible (ignored)
            push_record(&mut raw, 3, &alternate);
            push_record(&mut raw, 5, &[]); // transition to history
            push_record(&mut raw, 4, &0u16.to_le_bytes()); // primary history
            push_record(&mut raw, 3, &hist_newest);
            push_record(&mut raw, 3, &hist_older);
            push_record(&mut raw, 6, &[]); // EOF

            let snapshot = TextSnapshot::parse(raw.clone(), 8, 2, 2).unwrap();
            assert_eq!(snapshot.geometry(), (8, 2, 2));
            assert_eq!(snapshot.cols(), 8);
            assert_eq!(snapshot.rows(), 2);
            assert_eq!(snapshot.scrollback(), 2);
            assert_eq!(snapshot.page_count(), 3);

            let texts: Vec<_> = snapshot
                .lines()
                .map(|row| (row.ascii_text(), row.wraps()))
                .collect();
            assert_eq!(
                texts,
                [
                    (Some("old0"), true),
                    (Some("new0"), false),
                    (Some("vis0"), false),
                    (Some("vis1"), true),
                ]
            );
            assert!(snapshot.row(4).is_none());

            // Wrong cols or row count is rejected.
            assert!(TextSnapshot::parse(raw.clone(), 9, 2, 2).is_none());
            assert!(TextSnapshot::parse(raw, 8, 3, 2).is_none());
        }

        #[test]
        fn decodes_v1_cells_styles_hyperlinks_and_grapheme_clusters() {
            let cols = 6u16;
            let mut page = Vec::new();
            page.extend_from_slice(&cols.to_le_bytes());
            page.extend_from_slice(&3u16.to_le_bytes()); // 3 rows
            page.extend_from_slice(&2u16.to_le_bytes()); // 2 styles
            page.extend_from_slice(&2u16.to_le_bytes()); // 2 hyperlinks
            page.extend_from_slice(&[0u8; 12]); // capacities

            // Style 1: visible, Style 2: invisible (bit 5)
            for (id, flags) in [(1u16, 0u16), (2u16, 1u16 << 5)] {
                page.extend_from_slice(&id.to_le_bytes());
                page.extend_from_slice(&[0u8; 12]); // colors
                page.extend_from_slice(&flags.to_le_bytes());
                page.extend_from_slice(&0u16.to_le_bytes()); // reserved
            }

            // Hyperlink 1 (implicit u32) and Hyperlink 2 (explicit bytes)
            page.extend_from_slice(&1u16.to_le_bytes());
            page.push(1);
            page.extend_from_slice(&7u32.to_le_bytes());
            push_bytes(&mut page, b"https://example.test/1");

            page.extend_from_slice(&2u16.to_le_bytes());
            page.push(2);
            push_bytes(&mut page, b"label");
            push_bytes(&mut page, b"https://example.test/2");

            // Row 0: 1-byte cells with embedded NUL -> ascii_text() is None
            page.push(0); // cell_bytes = 1, wrap = false
            page.extend_from_slice(&3u16.to_le_bytes());
            page.extend_from_slice(b"a\0b");

            // Row 1: 2-byte cells (BMP codepoints)
            page.push(1 << 4); // cell_bytes = 2
            page.extend_from_slice(&2u16.to_le_bytes());
            page.extend_from_slice(&('é' as u16).to_le_bytes());
            page.extend_from_slice(&('Ω' as u16).to_le_bytes());

            // Row 2: 8-byte cells with wide, spacer tail, cluster, hidden cluster, spacer head
            page.push((3 << 4) | 1); // cell_bytes = 8, wrap = true
            page.extend_from_slice(&5u16.to_le_bytes());
            for raw_cell in [
                encode_v1_cell_u64('界' as u32, 1, CellWidth::Wide),
                encode_v1_cell_u64(0, 1, CellWidth::SpacerTail),
                encode_v1_cell_u64('e' as u32, 1, CellWidth::Narrow),
                encode_v1_cell_u64('A' as u32, 2, CellWidth::Narrow),
                encode_v1_cell_u64(0, 0, CellWidth::SpacerHead),
            ] {
                page.extend_from_slice(&raw_cell.to_le_bytes());
            }

            // Clusters in reverse column order to exercise sorting, plus a hidden cluster.
            page.extend_from_slice(&2u32.to_le_bytes());
            // Hidden cluster at (row=2, col=3) should be skipped
            page.extend_from_slice(&2u16.to_le_bytes());
            page.extend_from_slice(&3u16.to_le_bytes());
            page.extend_from_slice(&1u16.to_le_bytes());
            page.extend_from_slice(&0x0301u32.to_le_bytes());
            // Visible cluster at (row=2, col=2)
            page.extend_from_slice(&2u16.to_le_bytes());
            page.extend_from_slice(&2u16.to_le_bytes());
            page.extend_from_slice(&1u16.to_le_bytes());
            page.extend_from_slice(&0x0301u32.to_le_bytes());

            let mut raw = SNAPSHOT_MAGIC_V1.to_vec();
            push_record(&mut raw, 2, &0u16.to_le_bytes());
            push_record(&mut raw, 3, &page);
            push_record(&mut raw, 5, &[]);
            push_record(&mut raw, 6, &[]);

            let snapshot = TextSnapshot::parse(raw, cols, 3, 0).unwrap();

            assert!(snapshot.row(0).unwrap().ascii_text().is_none());

            let mut row1 = Vec::new();
            snapshot.row(1).unwrap().visit_cells(false, |col, cell| {
                row1.push((col, cell.codepoint, cell.width, cell.hidden, cell.cluster));
            });
            assert_eq!(
                row1,
                [
                    (0, 'é' as u32, CellWidth::Narrow, false, None),
                    (1, 'Ω' as u32, CellWidth::Narrow, false, None),
                ]
            );

            let row2 = snapshot.row(2).unwrap();
            assert!(row2.wraps());
            let mut decoded = Vec::new();
            row2.visit_cells(true, |col, cell| {
                decoded.push((
                    col,
                    cell.codepoint,
                    cell.width,
                    cell.hidden,
                    cell.cluster.map(str::to_owned),
                ));
            });
            assert_eq!(
                decoded,
                [
                    (0, '界' as u32, CellWidth::Wide, false, None),
                    (1, 0, CellWidth::SpacerTail, false, None),
                    (
                        2,
                        'e' as u32,
                        CellWidth::Narrow,
                        false,
                        Some("e\u{301}".to_owned()),
                    ),
                    (3, 'A' as u32, CellWidth::Narrow, true, None),
                    (4, 0, CellWidth::SpacerHead, false, None),
                    (5, 0, CellWidth::Narrow, false, None),
                ]
            );

            // Trailing garbage byte inside a page must fail parsing.
            page.push(0);
            assert!(snapshot_page(&page, 0..page.len(), cols, 0).is_none());
        }
    }

    #[test]
    fn text_snapshot_decodes_ascii_wide_hidden_and_clusters() {
        let mut terminal = NativeTerminal::new(12, 3).unwrap();
        terminal.write("plain\r\n界e\u{301}\x1b[8mH\x1b[28m\r\nwrapwrapwrapX".as_bytes());
        let snapshot = terminal.capture_text_snapshot().unwrap();
        assert_eq!(snapshot.geometry(), (12, 3, terminal.history_rows()));

        let first = snapshot.row(0).unwrap();
        assert_eq!(first.ascii_text(), Some("plain"));
        assert!(!first.wraps());

        let mixed = snapshot.row(1).unwrap();
        assert!(mixed.ascii_text().is_none());
        let mut cells = Vec::new();
        mixed.visit_cells(false, |col, cell| {
            cells.push((
                col,
                cell.codepoint,
                cell.width,
                cell.hidden,
                cell.cluster.map(str::to_owned),
            ));
        });
        assert_eq!(cells[0], (0, '界' as u32, CellWidth::Wide, false, None));
        assert_eq!(cells[1], (1, 0, CellWidth::SpacerTail, false, None));
        assert_eq!(
            cells[2],
            (
                2,
                'e' as u32,
                CellWidth::Narrow,
                false,
                Some("e\u{301}".to_owned())
            )
        );
        assert_eq!(cells[3], (3, 'H' as u32, CellWidth::Narrow, true, None));

        let wrapped = snapshot.row(2).unwrap();
        assert!(wrapped.wraps());
    }
}
