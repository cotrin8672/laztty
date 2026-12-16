#![forbid(unsafe_code)]

mod capture;
mod parse;

pub(crate) use capture::CsiCapture;

use crate::{Cell, CursorShape, Rgb};
use laztty_ghostty::RenderColors;
use parse::{CoordTarget, parse_color_spec, parse_coord_group, parse_single_u32};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    time::{Duration, Instant},
};

/// Upper bound on active extra cursors to protect memory and wire framing.
pub const MAX_EXTRA_CURSORS: usize = 16_384;

/// Bounded hold after a clear-all command (`CSI > 0 SP q` / `CSI > 0;4 SP q`) so
/// Neovim's clear + fresh-set redraw does not flash an intermediate empty frame
/// across PTY read splits, while preserving intentional clears.
const CLEAR_BATCH_DELAY: Duration = Duration::from_millis(20);

/// Supported first-parameter operations advertised in response to `CSI > SP q`.
const SUPPORTED_OPERATIONS: &[u8] = b"\x1b[>0;1;2;3;29;30;40;100;101 q";

/// A resolved screen-space extra cursor ready for rendering or wire transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraCursor {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    pub blinking: bool,
    pub fg: Rgb,
    pub bg: Rgb,
    pub border: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoredShape {
    Block,
    Beam,
    Underline,
    FollowMain,
}

impl StoredShape {
    fn code(self) -> u8 {
        match self {
            Self::Block => 1,
            Self::Beam => 2,
            Self::Underline => 3,
            Self::FollowMain => 29,
        }
    }

    fn resolve(self, main: CursorShape) -> CursorShape {
        match self {
            Self::Block => CursorShape::Block,
            Self::Beam => CursorShape::Beam,
            Self::Underline => CursorShape::Underline,
            Self::FollowMain => main,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ColorSpec {
    #[default]
    Default,
    ReverseVideo,
    Palette(u8),
    Rgb(Rgb),
}

impl ColorSpec {
    fn write_reply(self, out: &mut String) {
        match self {
            Self::Default => out.push('0'),
            Self::ReverseVideo => out.push('1'),
            Self::Palette(index) => {
                let _ = write!(out, "5:{index}");
            }
            Self::Rgb(Rgb { r, g, b }) => {
                let _ = write!(out, "2:{r}:{g}:{b}");
            }
        }
    }
}

struct PendingClear {
    held: BTreeMap<(u16, u16), StoredShape>,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct MultipleCursors {
    /// Active screen-space extra cursors, ordered by `(row, col)`.
    cursors: BTreeMap<(u16, u16), StoredShape>,
    text_color: ColorSpec,
    cursor_color: ColorSpec,
    pending_clear: Option<PendingClear>,
    #[cfg(test)]
    test_clear_time: Option<Instant>,
}

pub(crate) struct ResolveContext<'a> {
    pub cols: u16,
    pub rows: u16,
    pub scroll_offset: usize,
    pub main_shape: CursorShape,
    pub blinking: bool,
    pub colors: &'a RenderColors,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor_fg: Rgb,
    pub cursor_bg: Rgb,
    pub cursor_border: Rgb,
    pub cells: &'a [Cell],
}

impl MultipleCursors {
    /// Apply a parsed `CSI > <params> SP q` body. Returns an optional PTY reply.
    pub(crate) fn apply(
        &mut self,
        raw_params: &[u8],
        grid: (u16, u16),
        primary_cursor: (u16, u16),
    ) -> Option<Vec<u8>> {
        if raw_params.is_empty() {
            return Some(SUPPORTED_OPERATIONS.to_vec());
        }
        let mut groups = raw_params.split(|&b| b == b';');
        let first = groups.next()?;
        let op = parse_single_u32(first)?;
        match op {
            100 => {
                if groups.next().is_some() {
                    return None;
                }
                Some(self.reply_state(grid))
            }
            101 => {
                if groups.next().is_some() {
                    return None;
                }
                Some(self.reply_colors())
            }
            30 => {
                if let Some(color) = parse_color_spec(groups) {
                    self.text_color = color;
                }
                None
            }
            40 => {
                if let Some(color) = parse_color_spec(groups) {
                    self.cursor_color = color;
                }
                None
            }
            0 => {
                let remaining: Vec<&[u8]> = groups.collect();
                if remaining.is_empty() {
                    self.begin_deferred_clear();
                } else {
                    let full_screen = remaining.len() == 1 && remaining[0] == b"4";
                    if full_screen {
                        self.begin_deferred_clear();
                    } else {
                        for group in remaining {
                            if let Some(target) = parse_coord_group(group, grid, primary_cursor) {
                                match target {
                                    CoordTarget::Cell(row, col) => {
                                        self.cursors.remove(&(row, col));
                                    }
                                    CoordTarget::Rect { rows, cols } => {
                                        self.cursors.retain(|&(r, c), _| {
                                            !(rows.contains(&r) && cols.contains(&c))
                                        });
                                    }
                                }
                            }
                        }
                        if self.cursors.is_empty() {
                            self.pending_clear = None;
                        }
                    }
                }
                None
            }
            1 | 2 | 3 | 29 => {
                let shape = match op {
                    1 => StoredShape::Block,
                    2 => StoredShape::Beam,
                    3 => StoredShape::Underline,
                    29 => StoredShape::FollowMain,
                    _ => unreachable!(),
                };
                let remaining: Vec<&[u8]> = groups.collect();
                if remaining.is_empty() {
                    let (col, row) = primary_cursor;
                    if col < grid.0 && row < grid.1 {
                        self.insert(row, col, shape);
                    }
                } else {
                    for group in remaining {
                        if let Some(target) = parse_coord_group(group, grid, primary_cursor) {
                            match target {
                                CoordTarget::Cell(row, col) => {
                                    self.insert(row, col, shape);
                                }
                                CoordTarget::Rect { rows, cols } => {
                                    'rect: for row in rows {
                                        for col in cols.clone() {
                                            if !self.insert(row, col, shape) {
                                                break 'rect;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !self.cursors.is_empty() {
                    self.pending_clear = None;
                }
                None
            }
            _ => None,
        }
    }

    fn insert(&mut self, row: u16, col: u16, shape: StoredShape) -> bool {
        if self.cursors.contains_key(&(row, col)) || self.cursors.len() < MAX_EXTRA_CURSORS {
            self.cursors.insert((row, col), shape);
            true
        } else {
            false
        }
    }

    fn begin_deferred_clear(&mut self) {
        if self.cursors.is_empty() {
            return;
        }
        let previous = std::mem::take(&mut self.cursors);
        if self.pending_clear.is_none() {
            self.pending_clear = Some(PendingClear {
                held: previous,
                deadline: self.clear_time(Instant::now) + CLEAR_BATCH_DELAY,
            });
        }
    }

    /// Clear extra cursors immediately without batching (e.g. ED 2/3/22, alt-screen switch).
    pub(crate) fn clear_immediately(&mut self) {
        self.cursors.clear();
        self.pending_clear = None;
    }

    /// Full terminal reset (`RIS` / `DECSTR`): clear extra cursors and reset colors.
    pub(crate) fn reset(&mut self) {
        self.cursors.clear();
        self.text_color = ColorSpec::Default;
        self.cursor_color = ColorSpec::Default;
        self.pending_clear = None;
    }

    /// Discard cursors that fall outside a resized grid.
    pub(crate) fn clip_to(&mut self, cols: u16, rows: u16) {
        self.cursors
            .retain(|&(row, col), _| col < cols && row < rows);
        if let Some(pending) = &mut self.pending_clear {
            pending
                .held
                .retain(|&(row, col), _| col < cols && row < rows);
            if pending.held.is_empty() {
                self.pending_clear = None;
            }
        }
    }

    fn clear_time(&self, wall_clock: impl FnOnce() -> Instant) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test_clear_time {
            return now;
        }
        wall_clock()
    }

    #[cfg(test)]
    pub(crate) fn set_test_clear_time(&mut self, now: Option<Instant>) {
        self.test_clear_time = now;
    }

    pub(crate) fn clear_is_held(&self) -> bool {
        self.pending_clear.is_some()
    }

    pub(crate) fn clear_deadline(&self) -> Option<Instant> {
        self.pending_clear.as_ref().map(|pending| pending.deadline)
    }

    pub(crate) fn clear_wakeup(&self) -> Option<Instant> {
        // Manual time only advances with a worker command, not an OS timer.
        #[cfg(test)]
        if self.test_clear_time.is_some() {
            return None;
        }
        self.clear_deadline()
    }

    pub(crate) fn expire_pending_clear(&mut self, now: Instant) -> bool {
        self.clear_deadline()
            .is_some_and(|at| at <= self.clear_time(|| now))
            && self.commit_pending_clear()
    }

    pub(crate) fn commit_pending_clear(&mut self) -> bool {
        self.pending_clear.take().is_some()
    }

    pub(crate) fn resolve_for_frame(
        &self,
        ctx: &ResolveContext<'_>,
        use_held_clear: bool,
    ) -> Vec<ExtraCursor> {
        let source = if use_held_clear
            && let Some(pending) = self
                .pending_clear
                .as_ref()
                .filter(|pending| pending.deadline > self.clear_time(Instant::now))
        {
            &pending.held
        } else {
            &self.cursors
        };
        if source.is_empty() {
            return Vec::new();
        }
        let mut result = Vec::with_capacity(source.len());
        for (&(row, col), &stored_shape) in source {
            if col >= ctx.cols || row >= ctx.rows {
                continue;
            }
            // Extra cursors live on the active screen. Project them into the
            // viewport by adding `scroll_offset`; any cursor scrolled past the
            // bottom of the viewport is omitted so extras never appear in scrollback.
            let Some(viewport_row) = usize::from(row)
                .checked_add(ctx.scroll_offset)
                .filter(|&y| y < usize::from(ctx.rows))
                .and_then(|y| u16::try_from(y).ok())
            else {
                continue;
            };
            let cell_index = usize::from(viewport_row) * usize::from(ctx.cols) + usize::from(col);
            let cell = ctx.cells.get(cell_index);
            let cell_fg = cell.map_or(ctx.default_fg, |c| c.fg);
            let cell_bg = cell.map_or(ctx.default_bg, |c| c.bg);
            let (bg, border) = match self.cursor_color {
                ColorSpec::Default => (ctx.cursor_bg, ctx.cursor_border),
                ColorSpec::ReverseVideo => (cell_fg, cell_fg),
                ColorSpec::Palette(index) => {
                    let color = ctx.colors.palette(index);
                    (color, color)
                }
                ColorSpec::Rgb(color) => (color, color),
            };
            let fg = match self.text_color {
                ColorSpec::Default => {
                    if self.cursor_color == ColorSpec::ReverseVideo {
                        cell_bg
                    } else {
                        ctx.cursor_fg
                    }
                }
                ColorSpec::ReverseVideo => cell_bg,
                ColorSpec::Palette(index) => ctx.colors.palette(index),
                ColorSpec::Rgb(color) => color,
            };
            result.push(ExtraCursor {
                col,
                row: viewport_row,
                shape: stored_shape.resolve(ctx.main_shape),
                blinking: ctx.blinking,
                fg,
                bg,
                border,
            });
        }
        result
    }

    fn reply_state(&self, grid: (u16, u16)) -> Vec<u8> {
        let mut reply = String::from("\x1b[>100");
        for (&(row, col), &shape) in &self.cursors {
            if col < grid.0 && row < grid.1 {
                let _ = write!(
                    reply,
                    ";{}:{}:{}",
                    shape.code(),
                    u32::from(row) + 1,
                    u32::from(col) + 1
                );
            }
        }
        reply.push_str(" q");
        reply.into_bytes()
    }

    fn reply_colors(&self) -> Vec<u8> {
        let mut reply = String::from("\x1b[>101;");
        self.text_color.write_reply(&mut reply);
        reply.push(';');
        self.cursor_color.write_reply(&mut reply);
        reply.push_str(" q");
        reply.into_bytes()
    }
}
