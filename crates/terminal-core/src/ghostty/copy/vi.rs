#![forbid(unsafe_code)]

use super::super::{
    Terminal, TextHistory,
    grid::{GridPoint, GridSpace},
};
use crate::CopyMotion;
use ghostty_vt_rs_sys as vt;
use std::cell::{Cell as Counter, OnceCell};
use std::iter::successors;

const WORD_SEPARATORS: &str = ",│`|:\"' ()[]{}<>\t";
const DIRECT_GRID_READS: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Backward,
    Forward,
}

impl Direction {
    pub(super) fn opposite(self) -> Self {
        match self {
            Self::Backward => Self::Forward,
            Self::Forward => Self::Backward,
        }
    }
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    width: vt::CellWide::Type,
    cluster: bool,
}

impl Cell {
    const EMPTY: Self = Self {
        ch: ' ',
        width: vt::CellWide::NARROW,
        cluster: false,
    };

    fn blank(self) -> bool {
        matches!(self.ch, ' ' | '\t')
    }

    fn spacer(self) -> bool {
        matches!(
            self.width,
            vt::CellWide::SPACER_HEAD | vt::CellWide::SPACER_TAIL
        )
    }
}

/// A read-only view of the live Ghostty grid, with rows numbered from the
/// oldest retained row. A normal motion reads only the cells it crosses.
pub(super) struct ViGrid<'a> {
    terminal: &'a Terminal,
    reads: Counter<usize>,
    history: OnceCell<Option<TextHistory>>,
    pub(super) last_col: u16,
    pub(super) last_row: u32,
    pub(super) rows: u16,
    pub(super) viewport_top: u32,
}

impl<'a> ViGrid<'a> {
    pub(super) fn new(terminal: &'a Terminal) -> Self {
        let (cols, rows) = terminal.grid_size();
        let scrollbar = terminal.scrollbar();
        Self {
            terminal,
            reads: Counter::new(0),
            history: OnceCell::new(),
            last_col: cols - 1,
            last_row: scrollbar.total.saturating_sub(1) as u32,
            rows,
            viewport_top: scrollbar.offset as u32,
        }
    }

    pub(super) fn viewport_bottom(&self) -> u32 {
        self.viewport_top + u32::from(self.rows) - 1
    }

    fn bulk_history(&self) -> Option<&TextHistory> {
        // Looking up each cell separately walks Ghostty's history pages.
        // Long scans can reuse a single native bulk read for this motion.
        let reads = self.reads.get();
        if reads < DIRECT_GRID_READS {
            self.reads.set(reads + 1);
            return None;
        }
        self.history
            .get_or_init(|| self.terminal.text_history())
            .as_ref()
    }

    fn cell(&self, point: GridPoint) -> Option<Cell> {
        if let Some(history) = self.bulk_history() {
            let glyph = history.row(point.y)?.cell(point.x)?;
            return Some(Cell {
                ch: glyph.base.filter(|_| !glyph.hidden).unwrap_or(' '),
                width: glyph.width,
                cluster: glyph.has_cluster(),
            });
        }
        let reference = self
            .terminal
            .grid_ref(GridSpace::Screen, point.x, point.y)?;
        let cell = reference.packed_cell()?;
        let hidden = cell.has_styling() && reference.style().flags & vt::STYLE_FLAG_INVISIBLE != 0;
        let ch = if hidden {
            ' '
        } else {
            char::from_u32(cell.codepoint())
                .filter(|&ch| ch != '\0')
                .unwrap_or(' ')
        };
        Some(Cell {
            ch,
            width: cell.width(),
            cluster: !hidden && cell.has_cluster(),
        })
    }

    fn row_wrap(&self, y: u32) -> bool {
        if let Some(history) = self.bulk_history() {
            history.row(y).is_some_and(|row| row.wrap)
        } else {
            self.terminal.row_wrap(y)
        }
    }

    pub(super) fn glyph_start(&self, mut point: GridPoint) -> GridPoint {
        match self.cell(point).map(|cell| cell.width) {
            Some(vt::CellWide::SPACER_TAIL) => point.x = point.x.saturating_sub(1),
            Some(vt::CellWide::SPACER_HEAD) if point.x > 0 => {
                point.x -= 1;
                return self.glyph_start(point);
            }
            _ => {}
        }
        point
    }

    pub(super) fn glyph_end(&self, mut point: GridPoint) -> GridPoint {
        if self
            .cell(point)
            .is_some_and(|cell| cell.width == vt::CellWide::WIDE)
        {
            point.x = point.x.saturating_add(1).min(self.last_col);
        }
        point
    }

    fn step(&self, point: GridPoint, direction: Direction) -> Option<GridPoint> {
        let GridPoint { x, y } = point;
        match direction {
            Direction::Backward if x > 0 => Some(GridPoint { x: x - 1, y }),
            Direction::Backward if y > 0 => Some(GridPoint {
                x: self.last_col,
                y: y - 1,
            }),
            Direction::Forward if x < self.last_col => Some(GridPoint { x: x + 1, y }),
            Direction::Forward if y < self.last_row => Some(GridPoint { x: 0, y: y + 1 }),
            _ => None,
        }
    }

    fn points_after(
        &self,
        point: GridPoint,
        direction: Direction,
    ) -> impl Iterator<Item = GridPoint> {
        successors(self.step(point, direction), move |&point| {
            self.step(point, direction)
        })
    }

    fn glyphs_after(
        &self,
        point: GridPoint,
        direction: Direction,
    ) -> impl Iterator<Item = (GridPoint, Cell)> {
        self.points_after(point, direction).filter_map(|point| {
            let cell = self.cell(point).unwrap_or(Cell::EMPTY);
            (!cell.spacer()).then_some((point, cell))
        })
    }

    fn horizontal(&self, point: GridPoint, direction: Direction) -> GridPoint {
        self.glyphs_after(point, direction)
            .next()
            .map(|(point, _)| point)
            .filter(|next| next.y == point.y || self.row_wrap(next.y.min(point.y)))
            .unwrap_or(point)
    }

    fn occupied(&self, y: u32) -> impl DoubleEndedIterator<Item = GridPoint> {
        (0..=self.last_col)
            .map(move |x| GridPoint { x, y })
            .filter(|&point| {
                self.cell(point)
                    .is_some_and(|cell| !cell.spacer() && !cell.blank())
            })
    }

    pub(super) fn line_start(&self, mut y: u32) -> u32 {
        while y > 0 && self.row_wrap(y - 1) {
            y -= 1;
        }
        y
    }

    pub(super) fn line_end(&self, mut y: u32) -> u32 {
        while y < self.last_row && self.row_wrap(y) {
            y += 1;
        }
        y
    }

    pub(super) fn end_of_content(&self, y: u32) -> GridPoint {
        if self.row_wrap(y) {
            return self.glyph_start(GridPoint {
                x: self.last_col,
                y,
            });
        }
        (0..=self.last_col)
            .rev()
            .map(|x| GridPoint { x, y })
            .find(|&point| {
                self.cell(point)
                    .is_some_and(|cell| cell.ch != ' ' || cell.cluster)
            })
            .unwrap_or(GridPoint { x: 0, y })
    }

    fn last(&self, point: GridPoint) -> GridPoint {
        let edge = self.glyph_end(point);
        if let Some(last) = self.occupied(point.y).next_back()
            && point.x < last.x
        {
            return last;
        }
        let right = GridPoint {
            x: self.last_col,
            y: point.y,
        };
        let wide_wrap = self
            .cell(right)
            .is_some_and(|cell| cell.width == vt::CellWide::SPACER_HEAD);
        if (edge.x == self.last_col || wide_wrap) && self.row_wrap(point.y) {
            let y = self.line_end(point.y);
            return self.occupied(y).next_back().unwrap_or(GridPoint {
                x: self.last_col,
                y,
            });
        }
        self.glyph_start(right)
    }

    fn first_occupied(&self, point: GridPoint) -> GridPoint {
        let first = self.occupied(point.y).next().unwrap_or(GridPoint {
            x: self.last_col,
            y: point.y,
        });
        if first != point {
            return first;
        }
        (self.line_start(point.y)..=self.line_end(point.y))
            .find_map(|row| self.occupied(row).next())
            .unwrap_or(first)
    }

    fn viewport_row(&self, row: u16) -> GridPoint {
        let y = self.viewport_top + u32::from(row);
        self.occupied(y).next().unwrap_or(GridPoint { x: 0, y })
    }

    fn semantic_edge(&self, point: GridPoint, direction: Direction) -> GridPoint {
        if self
            .cell(point)
            .is_none_or(|cell| WORD_SEPARATORS.contains(cell.ch))
        {
            return point;
        }
        let mut edge = point;
        for (next, cell) in self.glyphs_after(point, direction) {
            if (next.y != edge.y && !self.row_wrap(next.y.min(edge.y)))
                || WORD_SEPARATORS.contains(cell.ch)
            {
                break;
            }
            edge = next;
        }
        edge
    }

    fn semantic(&self, mut point: GridPoint, direction: Direction, end: bool) -> GridPoint {
        let converge = end == (direction == Direction::Forward);
        if !converge {
            point = self.semantic_edge(point, direction);
        }
        for (next, cell) in self.glyphs_after(point, direction) {
            point = next;
            if !cell.blank() {
                break;
            }
        }
        if converge {
            self.semantic_edge(point, direction)
        } else {
            point
        }
    }

    fn word(&self, point: GridPoint, direction: Direction, end: bool) -> GridPoint {
        if end == (direction == Direction::Forward) {
            let mut position = point;
            let mut seen_word = false;
            for (next, cell) in self.glyphs_after(point, direction) {
                if cell.blank() {
                    if seen_word {
                        break;
                    }
                } else {
                    seen_word = true;
                }
                position = next;
            }
            position
        } else {
            let mut position = point;
            let mut seen_blank = self.cell(point).is_none_or(Cell::blank);
            for (next, cell) in self.glyphs_after(point, direction) {
                position = next;
                if cell.blank() {
                    seen_blank = true;
                } else if seen_blank {
                    break;
                }
            }
            position
        }
    }

    fn bracket(&self, point: GridPoint) -> Option<GridPoint> {
        let origin = self.cell(point)?.ch;
        let (target, direction) = match origin {
            '(' => (')', Direction::Forward),
            '[' => (']', Direction::Forward),
            '{' => ('}', Direction::Forward),
            '<' => ('>', Direction::Forward),
            ')' => ('(', Direction::Backward),
            ']' => ('[', Direction::Backward),
            '}' => ('{', Direction::Backward),
            '>' => ('<', Direction::Backward),
            _ => return None,
        };
        let mut depth = 0usize;
        for point in self.points_after(point, direction) {
            let ch = self.cell(point)?.ch;
            if ch == origin {
                depth += 1;
            } else if ch == target {
                if depth == 0 {
                    return Some(point);
                }
                depth -= 1;
            }
        }
        None
    }

    fn paragraph(&self, rows: impl Iterator<Item = u32>, edge: u32) -> GridPoint {
        let empty = |y| {
            !self.row_wrap(y)
                && (0..=self.last_col).all(|x| {
                    self.cell(GridPoint { x, y })
                        .is_none_or(|cell| cell.blank() && !cell.spacer() && !cell.cluster)
                })
        };
        let y = rows
            .skip_while(|&y| empty(y))
            .find(|&y| empty(y))
            .unwrap_or(edge);
        GridPoint { x: 0, y }
    }

    pub(super) fn jump(
        &self,
        point: GridPoint,
        direction: Direction,
        target: char,
        before: bool,
        repeat: bool,
    ) -> Option<GridPoint> {
        let found = self
            .glyphs_after(point, direction)
            .take_while(|(next, _)| next.y == point.y)
            .skip(usize::from(before && repeat))
            .find(|(_, cell)| cell.ch == target && !cell.cluster)?
            .0;
        Some(if before {
            self.horizontal(found, direction.opposite())
        } else {
            found
        })
    }

    pub(super) fn motion(&self, point: GridPoint, motion: CopyMotion) -> GridPoint {
        use CopyMotion::*;
        use Direction::{Backward, Forward};

        self.glyph_start(match motion {
            Up => GridPoint {
                y: point.y.saturating_sub(1),
                ..point
            },
            Down => GridPoint {
                y: (point.y + 1).min(self.last_row),
                ..point
            },
            Left => self.horizontal(point, Backward),
            Right => self.horizontal(point, Forward),
            First => {
                let y = if point.x == 0 {
                    self.line_start(point.y)
                } else {
                    point.y
                };
                GridPoint { x: 0, y }
            }
            Last => self.last(point),
            FirstOccupied => self.first_occupied(point),
            High => self.viewport_row(0),
            Middle => self.viewport_row((self.rows / 2).saturating_sub(1)),
            Low => self.viewport_row(self.rows - 1),
            SemanticLeft => self.semantic(point, Backward, false),
            SemanticRight => self.semantic(point, Forward, false),
            SemanticLeftEnd => self.semantic(point, Backward, true),
            SemanticRightEnd => self.semantic(point, Forward, true),
            WordLeft => self.word(point, Backward, false),
            WordRight => self.word(point, Forward, false),
            WordLeftEnd => self.word(point, Backward, true),
            WordRightEnd => self.word(point, Forward, true),
            Bracket => self.bracket(point).unwrap_or(point),
            ParagraphUp => self.paragraph((0..point.y).rev(), 0),
            ParagraphDown => self.paragraph(point.y..self.last_row, self.last_row),
        })
    }
}
