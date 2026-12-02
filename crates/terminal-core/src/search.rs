use super::{Frame, Screen, TerminalSession};
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point},
    term::cell::{Cell, Flags, LineLength},
};
use regex::{Regex, RegexBuilder};
use std::{ops::RangeInclusive, sync::atomic::Ordering};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum MatchType {
    #[default]
    CaseSensitive,
    IgnoreCase,
    SmartCase,
    Regex,
}

impl MatchType {
    pub fn label(self) -> &'static str {
        match self {
            Self::CaseSensitive => "case-sensitive",
            Self::IgnoreCase => "case-insensitive",
            Self::SmartCase => "smart-case",
            Self::Regex => "regex",
        }
    }
    pub fn next(self) -> Self {
        match self {
            Self::CaseSensitive => Self::IgnoreCase,
            Self::IgnoreCase => Self::SmartCase,
            Self::SmartCase => Self::Regex,
            Self::Regex => Self::CaseSensitive,
        }
    }
}

pub struct HistorySearch {
    query: String,
    kind: MatchType,
    pattern: Option<Regex>,
    revision: Option<u64>,
    matches: Vec<(i64, i64)>,
    current: usize,
    reveal: bool,
}

impl HistorySearch {
    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn kind(&self) -> MatchType {
        self.kind
    }
    pub fn count(&self) -> usize {
        self.matches.len()
    }
    pub fn number(&self) -> usize {
        self.matches.len().saturating_sub(self.current)
    }
    pub fn invalid(&self) -> bool {
        !self.query.is_empty() && self.pattern.is_none()
    }

    pub fn set_query(&mut self, query: String, kind: MatchType) {
        self.kind = kind;
        self.query = query;
        self.pattern = if self.query.is_empty() {
            None
        } else {
            let source = if kind == MatchType::Regex {
                self.query.clone()
            } else {
                regex::escape(&self.query)
            };
            RegexBuilder::new(&source)
                .case_insensitive(
                    kind == MatchType::IgnoreCase
                        || (kind == MatchType::SmartCase
                            && !self.query.chars().any(char::is_uppercase)),
                )
                .build()
                .ok()
        };
        self.revision = None;
        self.reveal = true;
    }

    fn refresh(&mut self, screen: &Screen) {
        if self.revision == Some(screen.revision) {
            return;
        }
        let reset = self.revision.is_none();
        let was_empty = self.matches.is_empty();
        self.matches.clear();
        if let Some(pattern) = &self.pattern {
            screen.find_matches(pattern, &mut self.matches);
        }
        let last = self.count().saturating_sub(1);
        self.current = if reset || was_empty {
            last
        } else {
            self.current.min(last)
        };
        self.reveal |= was_empty && !self.matches.is_empty();
        self.revision = Some(screen.revision);
    }

    pub fn visible_matches(
        &self,
        frame: &Frame,
    ) -> impl Iterator<Item = (RangeInclusive<usize>, bool)> + '_ {
        let top = -(frame.scroll_offset as i64) * i64::from(frame.cols);
        let end = top + frame.cells.len() as i64;
        let first = self.matches.partition_point(|&(_, b)| b < top);
        self.matches[first..]
            .iter()
            .copied()
            .take_while(move |&(a, _)| a < end)
            .enumerate()
            .map(move |(i, (a, b))| {
                (
                    (a.max(top) - top) as usize..=(b.min(end - 1) - top) as usize,
                    first + i == self.current,
                )
            })
    }
}

/// A wide glyph has one text-bearing cell and up to two layout spacers.
fn append_visible_text(cell: &Cell, text: &mut String) -> bool {
    if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        return false;
    }
    if cell.flags.contains(Flags::HIDDEN) {
        text.push(' ');
    } else {
        text.push(cell.c);
        if let Some(extra) = cell.zerowidth() {
            text.extend(extra);
        }
    }
    true
}

impl Screen {
    fn text_for_hit(&self, (first, last): (i64, i64)) -> String {
        let width = self.term.columns() as i64;
        let mut text = String::new();
        for i in first..=last {
            let point = Point::new(
                Line(i.div_euclid(width) as i32),
                Column(i.rem_euclid(width) as usize),
            );
            append_visible_text(&self.term.grid()[point], &mut text);
        }
        text
    }

    fn find_matches(&self, pattern: &Regex, hits: &mut Vec<(i64, i64)>) {
        let grid = self.term.grid();
        let width = grid.columns() as i64;
        let mut text = String::new();
        // Each grapheme maps its exclusive UTF-8 end to the occupied VT cells.
        let mut positions = Vec::new();
        for y in grid.topmost_line().0..=grid.bottommost_line().0 {
            let row = &grid[Line(y)];
            for (col, cell) in row[..row.line_length()].iter().enumerate() {
                if !append_visible_text(cell, &mut text) {
                    continue;
                }
                let first = i64::from(y) * width + col as i64;
                positions.push((
                    text.len(),
                    first,
                    first + i64::from(cell.flags.contains(Flags::WIDE_CHAR)),
                ));
            }
            if row[Column(grid.columns() - 1)]
                .flags
                .contains(Flags::WRAPLINE)
                && y < grid.bottommost_line().0
            {
                continue;
            }
            for m in pattern.find_iter(&text).filter(|m| !m.is_empty()) {
                let a = positions.partition_point(|p| p.0 <= m.start());
                let b = positions.partition_point(|p| p.0 < m.end());
                hits.push((positions[a].1, positions[b].2));
            }
            text.clear();
            positions.clear();
        }
    }
}

impl TerminalSession {
    pub fn search_match_text(&self, search: &mut HistorySearch) -> Option<String> {
        let screen = self.shared.screen.lock().unwrap();
        search.refresh(&screen);
        search
            .matches
            .get(search.current)
            .map(|&hit| screen.text_for_hit(hit))
    }

    pub fn begin_search(&self) -> HistorySearch {
        let screen = self.shared.screen.lock().unwrap();
        let mut search = HistorySearch {
            query: String::new(),
            kind: MatchType::default(),
            pattern: None,
            revision: None,
            matches: Vec::new(),
            current: 0,
            reveal: true,
        };
        let selected = screen.selected_text().unwrap_or_default();
        let selected = selected.trim_end_matches(['\r', '\n']);
        let (query, kind) = if selected.is_empty() {
            screen.last_search.clone()
        } else {
            (selected.to_owned(), MatchType::default())
        };
        search.set_query(query, kind);
        search
    }

    pub fn search_step(&self, search: &mut HistorySearch, newer: bool, page: bool) {
        let screen = self.shared.screen.lock().unwrap();
        search.refresh(&screen);
        let n = search.count();
        if n == 0 {
            return;
        }
        let current = search.current;
        let cells =
            (screen.term.screen_lines().saturating_sub(1).max(1) * screen.term.columns()) as i64;
        search.current = match (newer, page) {
            (true, false) => (current + 1) % n,
            (false, false) => (current + n - 1) % n,
            (true, true) => {
                let i = search
                    .matches
                    .partition_point(|h| h.0 < search.matches[current].0 + cells);
                if current + 1 == n { 0 } else { i.min(n - 1) }
            }
            (false, true) => {
                let i = search
                    .matches
                    .partition_point(|h| h.0 <= search.matches[current].0 - cells);
                if current == 0 {
                    n - 1
                } else {
                    i.saturating_sub(1)
                }
            }
        };
        search.reveal = true;
    }

    pub fn search_snapshot(&self, search: &mut HistorySearch) -> Frame {
        self.shared.pending.store(false, Ordering::Release);
        let mut screen = self.shared.screen.lock().unwrap();
        search.refresh(&screen);
        if std::mem::take(&mut search.reveal) {
            let grid = screen.term.grid();
            let offset = grid.display_offset() as i32;
            let dest = match search.matches.get(search.current) {
                Some(&(_, last)) => {
                    let y = last.div_euclid(grid.columns() as i64) as i32;
                    let height = grid.screen_lines() as i32;
                    let gap = if grid.history_size() <= 5 { 1 } else { 5 };
                    // Leave context around the match and keep the last row for the search bar.
                    let last_visible = (height - 2).max(0);
                    let gap = gap.min(height / 2).min(last_visible);
                    let row = (y + offset).clamp(gap, (height - gap).min(last_visible));
                    (row - y).max(0)
                }
                None if search.query.is_empty() => offset,
                None => 0,
            };
            screen.term.scroll_display(Scroll::Delta(dest - offset));
        }
        screen.frame()
    }

    pub fn end_search(&self, search: HistorySearch) {
        self.shared.screen.lock().unwrap().last_search = (search.query, search.kind);
        self.shared.dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn matches_map_to_wide_and_combining_cells_across_soft_wraps_only() {
        let mut screen = Screen::new(Size::new(5, 4).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(&mut screen, "abcd界e\u{301}Z\r\nnext".as_bytes());
        let found = |query| {
            let mut hits = Vec::new();
            screen.find_matches(&Regex::new(query).unwrap(), &mut hits);
            hits
        };
        assert_eq!(found("d界e\u{301}"), [(3, 7)]);
        assert_eq!(screen.text_for_hit((3, 7)), "d界e\u{301}");
        assert_eq!(found("界"), [(5, 6)]);
        assert_eq!(found("\u{301}"), [(7, 7)]);
        assert!(found("Znext").is_empty());
        assert!(found("^").is_empty());
        parser.advance(&mut screen, b"\r\x1b[8mhide\x1b[0m");
        assert_eq!(screen.text_for_hit((10, 13)), "    ");
    }
}
