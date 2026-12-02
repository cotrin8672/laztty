use super::{Screen, TerminalSession};
use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionRange, SelectionType},
    term::cell::Flags,
};
use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    Word,
    Line,
}

impl Screen {
    fn pointer(&self, col: u16, row: u16, right: bool) -> (Point, Side) {
        let grid = self.term.grid();
        let line =
            usize::from(row).min(grid.screen_lines() - 1) as i32 - grid.display_offset() as i32;
        let column = usize::from(col).min(grid.columns() - 1);
        (
            Point::new(Line(line), Column(column)),
            if right { Side::Right } else { Side::Left },
        )
    }
    pub(crate) fn begin_selection(&mut self, col: u16, row: u16, right: bool, kind: SelectionKind) {
        let (point, side) = self.pointer(col, row, right);
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Block => SelectionType::Block,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, point, side));
    }
    pub(crate) fn extend_selection(&mut self, col: u16, row: u16, right: bool) {
        let (point, side) = self.pointer(col, row, right);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }
    fn selection_bounds(&self) -> Option<SelectionRange> {
        let mut range = self.term.selection.as_ref()?.to_range(&self.term)?;
        if range.is_block {
            return (range.start.column <= range.end.column).then_some(range);
        }
        let grid = self.term.grid();
        if grid[range.start].flags.contains(Flags::WIDE_CHAR_SPACER) && range.start.column.0 > 0 {
            range.start.column.0 -= 1;
        }
        // A full-width grapheme that would start in the final column is
        // stored at column zero of the following row. Include the whole glyph.
        if grid[range.end]
            .flags
            .contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            let next = Point::new(range.end.line + 1, Column(0));
            if next.line <= grid.bottommost_line() && grid[next].flags.contains(Flags::WIDE_CHAR) {
                range.end = next;
            } else {
                range.end.column.0 = range.end.column.0.saturating_sub(1);
            }
        }
        if grid[range.end].flags.contains(Flags::WIDE_CHAR) && range.end.column < grid.last_column()
        {
            range.end.column.0 += 1;
        }
        (range.start <= range.end).then_some(range)
    }
    fn block_row(&self, range: &SelectionRange, line: Line) -> Option<(Point, Point)> {
        let grid = self.term.grid();
        let mut start = Point::new(line, range.start.column);
        let mut end = Point::new(line, range.end.column);
        if grid[start].flags.contains(Flags::WIDE_CHAR_SPACER) && start.column.0 > 0 {
            start.column.0 -= 1;
        }
        if grid[end].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            end.column.0 = end.column.0.checked_sub(1)?;
        } else if grid[end].flags.contains(Flags::WIDE_CHAR) && end.column < grid.last_column() {
            end.column.0 += 1;
        }
        (start <= end).then_some((start, end))
    }
    pub(crate) fn visible_selection(&self) -> Vec<RangeInclusive<usize>> {
        let Some(range) = self.selection_bounds() else {
            return Vec::new();
        };
        let grid = self.term.grid();
        let top = -(grid.display_offset() as i32);
        let bottom = top + grid.screen_lines() as i32 - 1;
        let index = |p: Point| (p.line.0 - top) as usize * grid.columns() + p.column.0;
        if range.is_block {
            return (range.start.line.0.max(top)..=range.end.line.0.min(bottom))
                .filter_map(|y| self.block_row(&range, Line(y)))
                .map(|(start, end)| index(start)..=index(end))
                .collect();
        }
        let start = range.start.max(Point::new(Line(top), Column(0)));
        let end = range.end.min(Point::new(Line(bottom), grid.last_column()));
        (start <= end)
            .then(|| index(start)..=index(end))
            .into_iter()
            .collect()
    }
    pub(crate) fn selected_text(&self) -> Option<String> {
        let range = self.selection_bounds()?;
        if range.is_block {
            let mut text = String::new();
            for y in range.start.line.0..=range.end.line.0 {
                if y != range.start.line.0 {
                    text.push_str("\r\n");
                }
                if let Some((start, end)) = self.block_row(&range, Line(y)) {
                    text.push_str(&self.term.bounds_to_string(start, end));
                }
            }
            return (!text.is_empty()).then_some(text);
        }
        let mut text = self.term.bounds_to_string(range.start, range.end);
        if self.term.selection.as_ref()?.ty == SelectionType::Lines {
            text.push('\n');
        }
        (!text.is_empty()).then(|| text.replace('\n', "\r\n"))
    }
    pub(crate) fn invalidate_written(&mut self, first: Point, last: Column) {
        if let Some(sel) = &self.term.selection
            && sel.intersects_range(first.line..=first.line)
            && let Some(bounds) = self.selection_bounds()
            && if bounds.is_block {
                self.block_row(&bounds, first.line)
                    .is_some_and(|(start, end)| first <= end && last >= start.column)
            } else {
                first <= bounds.end && Point::new(first.line, last) >= bounds.start
            }
        {
            self.term.selection = None;
        }
    }
}

impl TerminalSession {
    /// Extend from the existing mouse anchor or start an anchor at this cell.
    pub fn selection_shift_click(&self, col: u16, row: u16, right_half: bool, block: bool) {
        let mut screen = self.shared.screen.lock().unwrap();
        if let Some(selection) = &mut screen.term.selection {
            selection.ty = if block {
                SelectionType::Block
            } else {
                SelectionType::Simple
            };
            screen.extend_selection(col, row, right_half);
        } else {
            let kind = if block {
                SelectionKind::Block
            } else {
                SelectionKind::Simple
            };
            screen.begin_selection(col, row, right_half, kind);
        }
        drop(screen);
        self.shared.dirty();
    }

    pub fn selection_start(&self, col: u16, row: u16, right_half: bool, kind: SelectionKind) {
        self.shared
            .screen
            .lock()
            .unwrap()
            .begin_selection(col, row, right_half, kind);
        self.shared.dirty();
    }
    pub fn selection_extend(&self, col: u16, row: u16, right_half: bool) {
        self.shared
            .screen
            .lock()
            .unwrap()
            .extend_selection(col, row, right_half);
        self.shared.dirty();
    }
    pub fn clear_selection(&self) {
        if self
            .shared
            .screen
            .lock()
            .unwrap()
            .term
            .selection
            .take()
            .is_some()
        {
            self.shared.dirty();
        }
    }
    pub fn selection_text(&self) -> Option<String> {
        self.shared.screen.lock().unwrap().selected_text()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;
    use alacritty_terminal::{grid::Scroll, vte::ansi::Processor};

    fn write(screen: &mut Screen, s: &str) {
        let mut parser: Processor = Processor::new();
        parser.advance(screen, s.as_bytes());
    }

    #[test]
    fn copy_distinguishes_hard_and_soft_breaks_and_expands_both_halves() {
        let mut s = Screen::new(Size::new(5, 4).unwrap());
        write(&mut s, "abc👩🏽‍💻xy\r\nend");
        s.begin_selection(0, 0, false, SelectionKind::Simple);
        assert!(s.selected_text().is_none());
        s.extend_selection(1, 1, true);
        assert_eq!(s.selected_text().as_deref(), Some("abc👩🏽‍💻xy"));
        s.extend_selection(2, 2, true);
        assert_eq!(s.selected_text().as_deref(), Some("abc👩🏽‍💻xy\r\nend"));
        s.begin_selection(4, 0, false, SelectionKind::Simple);
        s.extend_selection(4, 0, true);
        assert_eq!(
            s.visible_selection().as_slice(),
            std::slice::from_ref(&(3..=4))
        );
        assert_eq!(s.selected_text().as_deref(), Some("👩🏽‍💻"));
        s.begin_selection(2, 2, true, SelectionKind::Simple);
        s.extend_selection(0, 0, false);
        assert_eq!(s.selected_text().as_deref(), Some("abc👩🏽‍💻xy\r\nend"));
    }

    #[test]
    fn rectangle_expands_wide_cells_per_row_and_tracks_writes() {
        let mut s = Screen::new(Size::new(8, 4).unwrap());
        write(&mut s, "a界bcdef\r\n012界567\r\nAxe\u{301}DEF!!");
        s.begin_selection(3, 2, true, SelectionKind::Block);
        s.extend_selection(2, 0, false);
        assert_eq!(s.visible_selection(), [1..=3, 10..=12, 18..=19]);
        assert_eq!(
            s.selected_text().as_deref(),
            Some("界b\r\n2界\r\ne\u{301}D")
        );
        write(&mut s, "\x1b[2;7HZ");
        assert!(s.selected_text().is_some());
        write(&mut s, "\x1b[2;4HZ");
        assert!(s.selected_text().is_none());
    }

    #[test]
    fn semantic_and_logical_line_selection_cross_soft_wraps() {
        let mut s = Screen::new(Size::new(6, 4).unwrap());
        write(&mut s, "aa hello.txt zz");
        s.begin_selection(0, 1, true, SelectionKind::Word);
        assert_eq!(s.selected_text().as_deref(), Some("hello.txt"));
        s.begin_selection(0, 1, true, SelectionKind::Line);
        assert_eq!(s.selected_text().as_deref(), Some("aa hello.txt zz\r\n"));
        let mut s = Screen::new(Size::new(5, 3).unwrap());
        write(&mut s, "abcd𠮷!");
        s.begin_selection(4, 0, false, SelectionKind::Simple);
        s.extend_selection(4, 0, true);
        assert_eq!(s.selected_text().as_deref(), Some("𠮷"));
    }

    #[test]
    fn selected_output_tracks_history_and_replacement_drops_it() {
        let mut s = Screen::new(Size::new(10, 3).unwrap());
        write(&mut s, "first\r\nsecond\r\nthird");
        s.begin_selection(2, 1, false, SelectionKind::Word);
        write(&mut s, "\r\nfourth\r\nfifth");
        assert_eq!(s.selected_text().as_deref(), Some("second"));
        assert!(s.visible_selection().is_empty());
        s.term.scroll_display(Scroll::Top);
        assert_eq!(
            s.visible_selection().as_slice(),
            std::slice::from_ref(&(10..=15))
        );
        s.term.scroll_display(Scroll::Bottom);
        s.begin_selection(0, 1, false, SelectionKind::Word);
        write(&mut s, "\x1b[2;9HX");
        assert_eq!(s.selected_text().as_deref(), Some("fourth"));
        write(&mut s, "\x1b[2;2HX");
        assert_eq!(s.selected_text(), None);
    }
}
