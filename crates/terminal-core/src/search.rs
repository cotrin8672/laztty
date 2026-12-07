#![forbid(unsafe_code)]

use super::{Frame, Screen, Scroll, TerminalSession};
use crate::ghostty::SearchCapture;
use regex::{Regex, RegexBuilder};
use std::ops::RangeInclusive;
use std::sync::{Arc, MutexGuard};

#[cfg(test)]
mod regression;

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
    history: Option<(u64, Arc<SearchCapture>)>,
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

    fn finish_refresh(&mut self, revision: u64, was_empty: bool) {
        let reset = self.revision.is_none();
        let last = self.count().saturating_sub(1);
        self.current = if reset || was_empty {
            last
        } else {
            self.current.min(last)
        };
        self.reveal |= was_empty && !self.matches.is_empty();
        self.revision = Some(revision);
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

impl Screen {
    fn search_viewport(&self) -> (usize, usize, usize, i32) {
        let terminal = &self.ghostty;
        let (cols, rows) = terminal.grid_size();
        (
            cols.into(),
            rows.into(),
            terminal.history_rows() as usize,
            terminal.scroll_offset() as i32,
        )
    }
}

fn match_line(
    pattern: &Regex,
    text: &str,
    positions: &[(usize, i64, i64)],
    hits: &mut Vec<(i64, i64)>,
) {
    for m in pattern.find_iter(text).filter(|m| !m.is_empty()) {
        let a = positions.partition_point(|p| p.0 <= m.start());
        let b = positions.partition_point(|p| p.0 < m.end());
        hits.push((positions[a].1, positions[b].2));
    }
}

fn find_matches(history: &SearchCapture, pattern: &Regex, hits: &mut Vec<(i64, i64)>) {
    let (cols, rows, scrollback) = history.geometry();
    let total = scrollback as usize + usize::from(rows);
    let mut text = String::new();
    let mut positions = Vec::new();
    let mut index = 0;
    history.visit_rows(|row| {
        let mut end = (text.len(), positions.len());
        let first = (index as i64 - i64::from(scrollback)) * i64::from(cols);
        index += 1;
        let continues = index < total && row.wraps();
        row.visit_cells(continues, |col, cell| {
            if cell.spacer() {
                return;
            }
            cell.append_to(&mut text);
            let index = first + col as i64;
            let wide = i64::from(cell.width == ghostty_vt_rs_sys::CellWide::WIDE);
            positions.push((text.len(), index, index + wide));
            if cell.occupied() {
                end = (text.len(), positions.len());
            }
        });
        if continues {
            return;
        }
        text.truncate(end.0);
        positions.truncate(end.1);
        match_line(pattern, &text, &positions, hits);
        text.clear();
        positions.clear();
    });
}

impl TerminalSession {
    fn lock_search_screen(&self, search: &mut HistorySearch) -> MutexGuard<'_, Screen> {
        let mut screen = self.shared.screen.lock().unwrap();
        for _ in 0..2 {
            let revision = screen.revision;
            if search.revision == Some(revision) {
                return screen;
            }
            let Some(pattern) = search.pattern.as_ref() else {
                let was_empty = search.matches.is_empty();
                search.matches.clear();
                search.finish_refresh(revision, was_empty);
                return screen;
            };
            let history = match &search.history {
                Some((version, history)) if *version == revision => Some(Arc::clone(history)),
                _ => {
                    search.history = None;
                    screen.ghostty.search_capture().map(Arc::new)
                }
            };
            drop(screen);
            let mut matches = Vec::new();
            if let Some(history) = &history {
                find_matches(history, pattern, &mut matches);
            }
            screen = self.shared.screen.lock().unwrap();
            if screen.revision == revision {
                search.history = history.map(|history| (revision, history));
                let was_empty = search.matches.is_empty();
                search.matches = matches;
                search.finish_refresh(revision, was_empty);
                return screen;
            }
        }
        // Output can advance while a regex runs. Its redraw will retry;
        // coordinates from an earlier revision cannot be applied to this grid.
        search.matches.clear();
        search.revision = None;
        screen
    }

    pub fn search_match_text(&self, search: &mut HistorySearch) -> Option<String> {
        let screen = self.lock_search_screen(search);
        let hit = *search.matches.get(search.current)?;
        let (_, history) = search.history.as_ref()?;
        drop(screen);
        Some(history.text_for_hit(hit))
    }

    pub fn begin_search(&self) -> HistorySearch {
        let mut screen = self.shared.screen.lock().unwrap();
        screen.scroll_fraction = 0.0;
        let mut search = HistorySearch {
            query: String::new(),
            kind: MatchType::default(),
            pattern: None,
            revision: None,
            history: None,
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
        let mut screen = self.lock_search_screen(search);
        screen.scroll_fraction = 0.0;
        let n = search.count();
        if n == 0 {
            return;
        }
        let current = search.current;
        let (cols, rows, _, _) = screen.search_viewport();
        let cells = (rows.saturating_sub(1).max(1) * cols) as i64;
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
        self.acknowledge_redraw();
        let mut screen = self.lock_search_screen(search);
        if search.revision.is_some() && std::mem::take(&mut search.reveal) {
            let (cols, rows, history, offset) = screen.search_viewport();
            let dest = match search.matches.get(search.current) {
                Some(&(_, last)) => {
                    let y = last.div_euclid(cols as i64) as i32;
                    let height = rows as i32;
                    let gap = if history <= 5 { 1 } else { 5 };
                    // Leave context around the match and keep the last row for the search bar.
                    let last_visible = (height - 2).max(0);
                    let gap = gap.min(height / 2).min(last_visible);
                    let row = (y + offset).clamp(gap, (height - gap).min(last_visible));
                    (row - y).max(0)
                }
                None if search.query.is_empty() => offset,
                None => 0,
            };
            screen.scroll_fraction = 0.0;
            screen.ghostty.scroll(Scroll::Delta(dest - offset));
        }
        screen.frame_for_display(false)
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

    #[test]
    fn native_search_uses_ghostty_wrap_and_wide_cell_positions() {
        let mut screen = Screen::new(Size::new(5, 4).unwrap()).unwrap();
        screen.write_output("abcd界e\u{301}ZQ\r\nnext".as_bytes());
        let history = screen.ghostty.search_capture().unwrap();

        let mut matches = Vec::new();
        find_matches(&history, &Regex::new("d界e\u{301}Z").unwrap(), &mut matches);
        assert_eq!(matches, [(3, 8)]);
        assert_eq!(history.text_for_hit(matches[0]), "d界e\u{301}Z");
        let mut hard_break = Vec::new();
        find_matches(&history, &Regex::new("Qnext").unwrap(), &mut hard_break);
        assert!(hard_break.is_empty());
    }

    #[test]
    fn native_search_captures_both_sides_of_a_scrolled_viewport() {
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        screen.write_output(
            "old,\x1b[8mX\x1b[28me\u{301},\r\none\r\ntwo\r\nthree\r\nfour\r\nnew".as_bytes(),
        );
        screen.ghostty.scroll(Scroll::Delta(2));
        let viewport_text = || {
            screen
                .frame()
                .cells
                .into_iter()
                .map(|cell| cell.text)
                .collect::<String>()
        };
        let before = viewport_text();
        let history = screen.ghostty.search_capture().unwrap();
        let mut matches = Vec::new();
        find_matches(
            &history,
            &Regex::new("old|, e\u{301},|new").unwrap(),
            &mut matches,
        );
        assert_eq!(matches, [(-30, -28), (-27, -24), (20, 22)]);
        let text: Vec<_> = matches
            .iter()
            .map(|&hit| history.text_for_hit(hit))
            .collect();
        assert_eq!(text, ["old", ", e\u{301},", "new"]);
        assert_eq!(viewport_text(), before);
    }

    #[test]
    fn matches_map_to_wide_and_combining_cells_across_soft_wraps_only() {
        let mut screen = Screen::new(Size::new(5, 4).unwrap()).unwrap();
        screen.write_output("abcd界e\u{301}Z\r\nnext".as_bytes());
        let history = screen.ghostty.search_capture().unwrap();
        let found = |query| {
            let mut hits = Vec::new();
            find_matches(&history, &Regex::new(query).unwrap(), &mut hits);
            hits
        };
        assert_eq!(found("d界e\u{301}"), [(3, 7)]);
        assert_eq!(history.text_for_hit((3, 7)), "d界e\u{301}");
        assert_eq!(found("界"), [(5, 6)]);
        assert_eq!(found("\u{301}"), [(7, 7)]);
        assert!(found("Znext").is_empty());
        assert!(found("^").is_empty());

        screen.write_output(b"\r\x1b[8mhide\x1b[0m");
        let history = screen.ghostty.search_capture().unwrap();
        assert_eq!(history.text_for_hit((10, 13)), "    ");
    }

    #[test]
    fn search_trims_only_default_padding_and_hides_styled_graphemes() {
        let mut screen = Screen::new(Size::new(6, 4).unwrap()).unwrap();
        screen.write_output("abc   d\r\nxy  \r\nQ\x1b[8mA\u{301}B\x1b[28mZ".as_bytes());
        let history = screen.ghostty.search_capture().unwrap();
        let mut hits = Vec::new();
        find_matches(
            &history,
            &Regex::new("abc {3}d|xy {2}$|Q {2}Z$").unwrap(),
            &mut hits,
        );
        let texts: Vec<_> = hits
            .into_iter()
            .map(|hit| history.text_for_hit(hit))
            .collect();
        assert_eq!(texts, ["abc   d", "xy  ", "Q  Z"]);
    }
}
