#![forbid(unsafe_code)]

use super::{
    Terminal,
    history::{TextGlyph, TextHistory, TextRow},
};
use laztty_ghostty::{TextSnapshot, TextSnapshotRow};

mod kitty_guard;
pub(super) use kitty_guard::KittyApcPrefix;

pub(crate) enum SearchCapture {
    Snapshot(TextSnapshot),
    Rendered(TextHistory),
}

impl Terminal {
    pub(crate) fn search_capture(&mut self) -> Option<SearchCapture> {
        let scrollback = self.native.history_rows();
        let (_, rows) = self.native.grid_size();
        // The snapshot includes both screens and can serialize an unfinished
        // Kitty transfer even at VT ground, before image memory is reported.
        // Retain any uncertainty about partial transfers until a full reset.
        if scrollback >= u32::from(rows)
            && !self.native.alternate()
            && !self.used_text_sizing()
            && !self.kitty_apc.may_have_partial_image()
            && self.at_ground()
            && let Some(snapshot) = self.native.capture_text_snapshot()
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
    Snapshot(TextSnapshotRow<'a>),
    Rendered(TextRow<'a>),
}

impl SearchCapture {
    pub(crate) fn geometry(&self) -> (u16, u16, u32) {
        match self {
            Self::Snapshot(snapshot) => snapshot.geometry(),
            Self::Rendered(history) => (history.cols, history.rows, history.scrollback),
        }
    }

    pub(crate) fn visit_rows(&self, mut visit: impl FnMut(SearchRow<'_>)) {
        match self {
            Self::Snapshot(snapshot) => {
                for row in snapshot.lines() {
                    visit(SearchRow(RowSource::Snapshot(row)));
                }
            }
            Self::Rendered(history) => {
                for row in history.lines() {
                    visit(SearchRow(RowSource::Rendered(row)));
                }
            }
        }
    }

    pub(crate) fn recent_text(&self, lines: Option<u32>) -> anyhow::Result<String> {
        self.recent_text_bounded(lines, 2 * 1024 * 1024)
    }

    fn recent_text_bounded(&self, lines: Option<u32>, limit: usize) -> anyhow::Result<String> {
        let (_, rows, scrollback) = self.geometry();
        let count = lines.unwrap_or(u32::from(rows));
        anyhow::ensure!((1..=10_000).contains(&count), "lines must be in 1..=10000");
        let start = (u64::from(rows) + u64::from(scrollback)).saturating_sub(u64::from(count));
        let mut index = 0;
        let mut result = String::new();
        let mut overflow = false;
        self.visit_rows(|row| {
            index += 1;
            if index > start && !overflow {
                overflow = !row.append_recent_text(&mut result, limit);
            }
        });
        anyhow::ensure!(!overflow, "terminal text exceeds 2 MiB; request fewer rows");
        Ok(result)
    }

    pub(crate) fn text_for_hit(&self, (first, last): (i64, i64)) -> String {
        let snapshot = match self {
            Self::Snapshot(snapshot) => snapshot,
            Self::Rendered(history) => return history.text_for_hit((first, last)),
        };
        let width = i64::from(snapshot.cols());
        let scrollback = i64::from(snapshot.scrollback());
        let mut text = String::new();
        for y in first.div_euclid(width)..=last.div_euclid(width) {
            let Some(row) = usize::try_from(y + scrollback)
                .ok()
                .and_then(|y| snapshot.row(y))
            else {
                break;
            };
            SearchRow(RowSource::Snapshot(row)).visit_cells(true, |col, cell| {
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
    /// Append one physical row without allocating trailing padding. Its
    /// newline counts towards the byte limit; concealed glyphs occupy blanks.
    fn append_recent_text(self, result: &mut String, limit: usize) -> bool {
        let mut spaces = 0usize;
        let mut glyph_text = String::new();
        let mut fits = true;
        self.visit_cells(false, |_, glyph| {
            if !fits || glyph.spacer() {
                return;
            }
            if glyph.hidden {
                spaces += usize::from(glyph.columns);
                return;
            }
            glyph_text.clear();
            glyph.append_to(&mut glyph_text);
            let visible = glyph_text.trim_end_matches(' ');
            if !visible.is_empty() {
                // Reserve the physical row's newline before appending text.
                fits = result
                    .len()
                    .saturating_add(spaces)
                    .saturating_add(visible.len())
                    < limit;
                if !fits {
                    return;
                }
                result.extend(std::iter::repeat_n(' ', spaces));
                result.push_str(visible);
                spaces = 0;
            }
            spaces += glyph_text.len() - visible.len();
        });
        fits &= result.len() < limit;
        if fits {
            result.push('\n');
        }
        fits
    }

    pub(crate) fn ascii_text(&self) -> Option<&'a str> {
        let RowSource::Snapshot(row) = &self.0 else {
            return None;
        };
        row.ascii_text()
    }

    pub(crate) fn wraps(&self) -> bool {
        match &self.0 {
            RowSource::Snapshot(row) => row.wraps(),
            RowSource::Rendered(row) => row.wrap,
        }
    }

    pub(crate) fn visit_cells(self, continues: bool, mut visit: impl FnMut(usize, TextGlyph<'a>)) {
        match self.0 {
            RowSource::Snapshot(row) => {
                row.visit_cells(continues, |col, cell| {
                    visit(
                        col,
                        TextGlyph::captured(cell.codepoint, cell.width, cell.hidden, cell.cluster),
                    );
                });
            }
            RowSource::Rendered(row) => {
                for (col, cell) in row.search_cells(continues).enumerate() {
                    visit(col, cell);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scroll, Size};
    use laztty_ghostty::CellWidth;

    #[test]
    fn recent_text_uses_the_latest_physical_rows_not_the_view_scroll_position() {
        let mut terminal = Terminal::new(Size::new(12, 3).unwrap()).unwrap();
        terminal.write("zero\r\none\r\ntwo\r\nthree\r\n界 e\u{301}\r\nlast".as_bytes());
        terminal.scroll(Scroll::Delta(2));
        let compact = terminal.search_capture().unwrap();
        assert!(matches!(compact, SearchCapture::Snapshot(_)));
        for capture in [
            compact,
            SearchCapture::Rendered(terminal.text_history().unwrap()),
        ] {
            assert_eq!(
                capture.recent_text(None).unwrap(),
                "three\n界 e\u{301}\nlast\n"
            );
            assert_eq!(capture.recent_text(Some(1)).unwrap(), "last\n");
            assert_eq!(
                capture.recent_text(Some(5)).unwrap(),
                "one\ntwo\nthree\n界 e\u{301}\nlast\n"
            );
            assert!(capture.recent_text(Some(0)).is_err());
            assert!(capture.recent_text(Some(10001)).is_err());
        }
    }

    #[test]
    fn recent_text_trims_physical_rows_masks_hidden_glyphs_and_bounds_utf8_output() {
        let mut terminal = Terminal::new(Size::new(8, 3).unwrap()).unwrap();
        terminal.write(
            "0\r\n1\r\n2\r\n3\r\nabc     Z界\r\n\x1b[8m界e\u{301}\x1b[28mQ\x1b[41m  \x1b[0m"
                .as_bytes(),
        );
        let compact = terminal.search_capture().unwrap();
        assert!(matches!(compact, SearchCapture::Snapshot(_)));
        let expected = "abc\nZ界\n   Q\n";
        for capture in [
            compact,
            SearchCapture::Rendered(terminal.text_history().unwrap()),
        ] {
            assert_eq!(capture.recent_text(None).unwrap(), expected);
            assert_eq!(
                capture.recent_text_bounded(None, expected.len()).unwrap(),
                expected
            );
            assert!(
                capture
                    .recent_text_bounded(None, expected.len() - 1)
                    .is_err()
            );
            assert_eq!(capture.recent_text_bounded(Some(1), 5).unwrap(), "   Q\n");
            assert!(capture.recent_text_bounded(Some(1), 4).is_err());
        }
        let mut blank = Terminal::new(Size::new(8, 2).unwrap()).unwrap();
        blank.write(b"A\r\n");
        let capture = blank.search_capture().unwrap();
        assert_eq!(capture.recent_text_bounded(None, 3).unwrap(), "A\n\n");
        assert!(capture.recent_text_bounded(None, 2).is_err());
    }

    #[test]
    fn recent_text_accepts_two_mib_and_rejects_one_more_output_byte() {
        let mut terminal = Terminal::new(Size::new(1024, 1).unwrap()).unwrap();
        let full = "x".repeat(1023);
        let line = format!("{full}\r\n");
        let mut text = line.repeat(2047);
        text.push_str(&full);
        terminal.write(text.as_bytes());
        let exact = terminal.search_capture().unwrap();
        assert!(matches!(exact, SearchCapture::Snapshot(_)));
        assert_eq!(
            exact.recent_text(Some(2048)).unwrap().len(),
            2 * 1024 * 1024
        );
        terminal.write(b"x");
        let over = terminal.search_capture().unwrap();
        assert!(over.recent_text(Some(2048)).is_err());
    }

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
            snapshot.page_count() >= 3,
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
