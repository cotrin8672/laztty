#![forbid(unsafe_code)]

use crate::{Cell, CursorShape, Rgb};
use laztty_ghostty::RenderColors;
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

/// Maximum raw parameter bytes captured for a single `CSI > ... SP q` sequence.
const MAX_CSI_BYTES: usize = 64 * 1024;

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
enum ColorSpec {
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

/// Narrow streaming capture of `CSI > <params> SP q` parameter bytes.
/// Runs alongside `vte::Parser` so sequences with >32 parameters (Neovim emits
/// up to 256 parameters per command) are preserved losslessly across arbitrary
/// PTY chunk boundaries.
#[derive(Default)]
pub(crate) struct CsiCapture {
    state: CaptureState,
    params: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum CaptureState {
    #[default]
    Idle,
    Esc,
    CsiStart,
    CsiParams,
    CsiSpace,
    Ready,
    Overflow,
}

impl CsiCapture {
    pub(crate) fn is_idle(&self) -> bool {
        self.state == CaptureState::Idle
    }

    pub(crate) fn reset(&mut self) {
        self.state = CaptureState::Idle;
        self.params.clear();
    }

    pub(crate) fn take_ready(&mut self) -> Option<Vec<u8>> {
        if self.state == CaptureState::Ready {
            self.state = CaptureState::Idle;
            Some(std::mem::take(&mut self.params))
        } else {
            self.reset();
            None
        }
    }

    pub(crate) fn advance(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.is_idle() {
                // Only ESC can start this capture. Most CSI sequences can
                // return to idle immediately when their first byte is known.
                let Some(escape) = bytes.iter().position(|&byte| byte == 0x1b) else {
                    return;
                };
                bytes = &bytes[escape..];
                if let [0x1b, b'[', first, rest @ ..] = bytes
                    && *first != b'>'
                    && *first != 0x1b
                    && !is_ignored_in_csi(*first)
                {
                    bytes = rest;
                    continue;
                }
            }
            let (&byte, rest) = bytes.split_first().unwrap();
            bytes = rest;
            if byte == 0x1b {
                self.state = CaptureState::Esc;
                self.params.clear();
                continue;
            }
            if is_ignored_in_csi(byte) && self.state != CaptureState::Idle {
                continue;
            }
            match self.state {
                CaptureState::Idle | CaptureState::Ready => {
                    self.state = CaptureState::Idle;
                    self.params.clear();
                }
                CaptureState::Esc => {
                    self.state = if byte == b'[' {
                        CaptureState::CsiStart
                    } else {
                        CaptureState::Idle
                    };
                }
                CaptureState::CsiStart => {
                    if byte == b'>' {
                        self.state = CaptureState::CsiParams;
                        self.params.clear();
                    } else {
                        self.state = CaptureState::Idle;
                    }
                }
                CaptureState::CsiParams => match byte {
                    b'0'..=b'9' | b':' | b';' => {
                        if self.params.len() < MAX_CSI_BYTES {
                            self.params.push(byte);
                        } else {
                            self.state = CaptureState::Overflow;
                            self.params.clear();
                        }
                    }
                    b' ' => self.state = CaptureState::CsiSpace,
                    _ => {
                        self.state = CaptureState::Idle;
                        self.params.clear();
                    }
                },
                CaptureState::CsiSpace => {
                    if byte == b'q' {
                        self.state = CaptureState::Ready;
                    } else {
                        self.state = CaptureState::Idle;
                        self.params.clear();
                    }
                }
                CaptureState::Overflow => match byte {
                    b'0'..=b'9' | b':' | b';' | b' ' => {}
                    _ => self.state = CaptureState::Idle,
                },
            }
        }
    }
}

fn is_ignored_in_csi(byte: u8) -> bool {
    matches!(byte, 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f)
}

#[derive(Default)]
pub(crate) struct MultipleCursors {
    /// Active screen-space extra cursors, ordered by `(row, col)`.
    cursors: BTreeMap<(u16, u16), StoredShape>,
    text_color: ColorSpec,
    cursor_color: ColorSpec,
    pending_clear: Option<PendingClear>,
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
        self.pending_clear.get_or_insert_with(|| PendingClear {
            held: previous,
            deadline: Instant::now() + CLEAR_BATCH_DELAY,
        });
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

    pub(crate) fn clear_deadline(&self) -> Option<Instant> {
        self.pending_clear.as_ref().map(|pending| pending.deadline)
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
                .filter(|pending| pending.deadline > Instant::now())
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

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return Some(0);
    }
    let mut value = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(value)
}

fn parse_single_u32(group: &[u8]) -> Option<u32> {
    if group.is_empty() || group.contains(&b':') {
        return None;
    }
    parse_u32(group)
}

fn parse_u8(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() {
        return None;
    }
    u8::try_from(parse_u32(bytes)?).ok()
}

fn parse_color_spec<'a>(mut groups: impl Iterator<Item = &'a [u8]>) -> Option<ColorSpec> {
    let Some(first) = groups.next() else {
        return Some(ColorSpec::Default);
    };
    if first.contains(&b':') {
        if groups.next().is_some() {
            return None;
        }
        let parts: Vec<&[u8]> = first.split(|&b| b == b':').collect();
        let space = parse_u32(parts.first().copied()?)?;
        match space {
            0 if parts.len() <= 2 && parts.get(1).is_none_or(|p| parse_u32(p) == Some(0)) => {
                Some(ColorSpec::Default)
            }
            1 if parts.len() == 2 && parse_u32(parts[1]) == Some(0) => {
                Some(ColorSpec::ReverseVideo)
            }
            5 if parts.len() == 2 => Some(ColorSpec::Palette(parse_u8(parts[1])?)),
            2 if parts.len() == 4 => Some(ColorSpec::Rgb(Rgb {
                r: parse_u8(parts[1])?,
                g: parse_u8(parts[2])?,
                b: parse_u8(parts[3])?,
            })),
            2 if parts.len() == 5 => Some(ColorSpec::Rgb(Rgb {
                r: parse_u8(parts[2])?,
                g: parse_u8(parts[3])?,
                b: parse_u8(parts[4])?,
            })),
            _ => None,
        }
    } else {
        let space = parse_u32(first)?;
        match space {
            0 => groups.next().is_none().then_some(ColorSpec::Default),
            1 => groups.next().is_none().then_some(ColorSpec::ReverseVideo),
            5 => {
                let index = parse_u8(groups.next()?)?;
                groups.next().is_none().then_some(ColorSpec::Palette(index))
            }
            2 => {
                let rest: Vec<&[u8]> = groups.collect();
                match rest.as_slice() {
                    [r, g, b] => Some(ColorSpec::Rgb(Rgb {
                        r: parse_u8(r)?,
                        g: parse_u8(g)?,
                        b: parse_u8(b)?,
                    })),
                    [_, r, g, b] => Some(ColorSpec::Rgb(Rgb {
                        r: parse_u8(r)?,
                        g: parse_u8(g)?,
                        b: parse_u8(b)?,
                    })),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

enum CoordTarget {
    Cell(u16, u16),
    Rect {
        rows: std::ops::RangeInclusive<u16>,
        cols: std::ops::RangeInclusive<u16>,
    },
}

fn parse_coord_group(
    group: &[u8],
    (cols, rows): (u16, u16),
    primary_cursor: (u16, u16),
) -> Option<CoordTarget> {
    if group.is_empty() || cols == 0 || rows == 0 {
        return None;
    }
    let parts: Vec<&[u8]> = group.split(|&b| b == b':').collect();
    let coord_type = parse_u32(parts[0])?;
    match coord_type {
        0 if parts.len() == 1 => {
            let (col, row) = primary_cursor;
            (col < cols && row < rows).then_some(CoordTarget::Cell(row, col))
        }
        2 if parts.len() == 3 => {
            let y = parse_u32(parts[1])?;
            let x = parse_u32(parts[2])?;
            if y == 0 || x == 0 || y > u32::from(rows) || x > u32::from(cols) {
                return None;
            }
            Some(CoordTarget::Cell((y - 1) as u16, (x - 1) as u16))
        }
        4 if (1..=5).contains(&parts.len()) => {
            let field = |idx: usize| -> Option<u32> {
                match parts.get(idx) {
                    Some(slice) => parse_u32(slice),
                    None => Some(0),
                }
            };
            let top = field(1)?.max(1);
            let left = field(2)?.max(1);
            let bottom = field(3)?;
            let right = field(4)?;
            let bottom = if bottom == 0 {
                u32::from(rows)
            } else {
                bottom.min(u32::from(rows))
            };
            let right = if right == 0 {
                u32::from(cols)
            } else {
                right.min(u32::from(cols))
            };
            if top > bottom || left > right || top > u32::from(rows) || left > u32::from(cols) {
                return None;
            }
            Some(CoordTarget::Rect {
                rows: (top - 1) as u16..=(bottom - 1) as u16,
                cols: (left - 1) as u16..=(right - 1) as u16,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn captures_the_same_csi_across_byte_boundaries() {
        type CaptureCase = (&'static [u8], bool, Option<&'static [u8]>);
        let cases: &[CaptureCase] = &[
            (b"plain\x1b[31mcolored\x1b[0m", true, None),
            (b"\x1b[31mcolored\x1b[>6;2:3 q", false, Some(b"6;2:3")),
            (b"\x1b[\x00>\x7f6;\x072:3 q", false, Some(b"6;2:3")),
            (b"\x1b[\x1b[>6;2:3 q", false, Some(b"6;2:3")),
            (b"\x1b[>\x1a6 q", true, None),
            (b"\x1b[0mplain\x1b[", false, None),
            (b"\x1b[>6;2:3 qplain", true, None),
        ];
        for &(bytes, idle, params) in cases {
            for split in 0..=bytes.len() {
                let mut capture = CsiCapture::default();
                capture.advance(&bytes[..split]);
                capture.advance(&bytes[split..]);
                assert_eq!(capture.is_idle(), idle, "{bytes:?} at {split}");
                assert_eq!(
                    capture.take_ready().as_deref(),
                    params,
                    "{bytes:?} at {split}"
                );
            }
        }
    }
}
