#![forbid(unsafe_code)]

use super::Terminal;
use crate::orzma_v2::{
    placeholder::{BASE, Colors, Marker, Shape},
    wire::Placement,
};
use crate::{
    Cell, Cursor, Frame, PrecedingRow, Screen, SizedText, SizedTextClip, SmolStr, Underline,
};
use crate::{InlineTicket, WebviewPlacement};
use laztty_ghostty::{
    CellContent, CellWidth, GridSpace, Overscan, PackedCell, RenderCell, RenderColors, RenderRow,
    RenderSnapshot, Rgb, Style, StyleId,
};
use std::sync::Arc;
use std::{collections::HashMap, ops::RangeInclusive};

struct Viewport {
    cells: Vec<Cell>,
    selection: Vec<RangeInclusive<usize>>,
    preceding: Option<PrecedingRow>,
    sized_rows: Vec<i32>,
}

#[derive(Clone, Copy)]
struct CachedStyle {
    fg: Rgb,
    style_bg: Option<Rgb>,
    inverse: bool,
    visible: bool,
    bold: bool,
    italic: bool,
    underline: Option<Underline>,
    strikeout: bool,
}

impl CachedStyle {
    fn unstyled(default_fg: Rgb) -> Self {
        Self {
            fg: default_fg,
            style_bg: None,
            inverse: false,
            visible: true,
            bold: false,
            italic: false,
            underline: None,
            strikeout: false,
        }
    }

    fn resolve(style: &Style, colors: &RenderColors) -> Self {
        let mut fg = style.foreground_color(colors);
        if style.faint() {
            fg = fg * 0.66;
        }
        let visible = !style.invisible();
        Self {
            fg,
            style_bg: style.background_color(colors),
            inverse: style.inverse(),
            visible,
            bold: style.bold(),
            italic: style.italic(),
            underline: style
                .underline()
                .filter(|_| visible)
                .map(|style_kind| Underline {
                    style: style_kind,
                    color: style.underline_color(colors),
                }),
            strikeout: visible && style.strikethrough(),
        }
    }

    fn into_cell(
        self,
        bg_override: Option<Rgb>,
        width: CellWidth,
        text: SmolStr,
        default_bg: Rgb,
    ) -> Cell {
        let bg = bg_override.or(self.style_bg);
        let bg_set = bg.is_some();
        let mut bg = bg.unwrap_or(default_bg);
        let mut fg = self.fg;
        if self.inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        Cell {
            text,
            fg,
            bg,
            default_background: !self.inverse && !bg_set,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strikeout: self.strikeout,
            wide: width == CellWidth::Wide,
            wide_spacer: matches!(width, CellWidth::SpacerTail | CellWidth::SpacerHead),
        }
    }
}

const STYLE_CACHE_CAP: usize = 8;
const KITTY_PLACEHOLDER: char = '\u{10EEEE}';

#[derive(Default)]
struct RowStyleCache {
    entries: [Option<(StyleId, CachedStyle)>; STYLE_CACHE_CAP],
    next: usize,
}

impl RowStyleCache {
    #[inline]
    fn get(&self, id: StyleId) -> Option<CachedStyle> {
        self.entries
            .iter()
            .flatten()
            .find_map(|&(cached_id, style)| (cached_id == id).then_some(style))
    }

    fn insert(&mut self, id: StyleId, style: CachedStyle) {
        self.entries[self.next] = Some((id, style));
        self.next = (self.next + 1) % STYLE_CACHE_CAP;
    }
}

fn viewport_cells(
    snapshot: &mut RenderSnapshot<'_>,
    cols: u16,
    rows: u16,
    colors: &RenderColors,
    plain: Option<PackedCell>,
    preceding: bool,
    text_sizing_used: bool,
) -> Option<Viewport> {
    let mut iterator = snapshot.rows()?;
    let len = usize::from(cols) * usize::from(rows);
    let mut viewport = Vec::with_capacity(len);
    let mut selection = Vec::new();
    let mut text_buffer = String::new();
    let mut sized_rows = Vec::new();
    let preceding = if preceding {
        let mut result = PrecedingRow {
            cells: Vec::with_capacity(usize::from(cols)),
            selection: Vec::new(),
            cursor: None,
        };
        let mut row = iterator.next_row()?;
        if text_sizing_used && row.raw().is_some_and(|row| row.has_sized_text()) {
            sized_rows.push(-1);
        }
        append_row(
            &mut row,
            cols,
            &mut result.cells,
            &mut result.selection,
            colors,
            plain,
            &mut text_buffer,
        )?;
        Some(result)
    } else {
        None
    };
    while let Some(mut row) = iterator.next_row() {
        if text_sizing_used && row.raw().is_some_and(|row| row.has_sized_text()) {
            sized_rows.push((viewport.len() / usize::from(cols)) as i32);
        }
        append_row(
            &mut row,
            cols,
            &mut viewport,
            &mut selection,
            colors,
            plain,
            &mut text_buffer,
        )?;
    }
    (viewport.len() == len).then_some(Viewport {
        cells: viewport,
        selection,
        preceding,
        sized_rows,
    })
}

struct VirtualCandidate {
    placement: Placement,
    shape: Shape,
    cells: Vec<(i32, usize, usize)>,
    bare: Vec<(i32, usize, Marker)>,
}

impl VirtualCandidate {
    fn record(&mut self, row: i32, col: usize, marker: Marker) {
        let index =
            usize::from(marker.row) * usize::from(self.placement.cols) + usize::from(marker.col);
        self.shape
            .add((i32::try_from(col).expect("grid column"), row), marker);
        self.cells.push((row, col, index));
    }

    fn resolve_bare(&mut self) {
        for (row, col, mut marker) in std::mem::take(&mut self.bare) {
            if let Some((x, y)) = self.shape.origin() {
                let (Ok(dx), Ok(dy)) = (
                    u16::try_from(i32::try_from(col).expect("grid column") - x),
                    u16::try_from(row - y),
                ) else {
                    continue;
                };
                if dx >= self.placement.cols || dy >= self.placement.rows {
                    continue;
                }
                marker.col = dx;
                marker.row = dy;
            }
            self.record(row, col, marker);
        }
    }
}

fn mark_virtual_row(
    native: &mut RenderRow<'_>,
    row: i32,
    cells: &[Cell],
    term: &Terminal,
    candidates: &mut HashMap<InlineTicket, VirtualCandidate>,
) -> Option<()> {
    if !cells.iter().any(|cell| cell.text.starts_with(BASE)) {
        return Some(());
    }
    let mut native = native.cells()?;
    let mut left = None;
    for (col, cell) in cells.iter().enumerate() {
        let marker = decode_virtual_cell(&mut native, col, cell, left);
        left = marker;
        let Some(marker) = marker else { continue };
        let Some((id, placement)) = term.apc_virtual_target(marker.content, marker.placement)
        else {
            continue;
        };
        if marker.col >= placement.cols || marker.row >= placement.rows {
            continue;
        }
        let candidate = candidates.entry(id).or_insert_with(|| VirtualCandidate {
            placement,
            shape: Shape::default(),
            bare: Vec::new(),
            cells: Vec::new(),
        });
        if cell.text.len() == BASE.len_utf8() {
            // The first marker after a TUI overwrite lost its left neighbor.
            // Resolve it against explicit coordinates from any surviving row.
            candidate.bare.push((row, col, marker));
        } else {
            candidate.record(row, col, marker);
        }
    }
    Some(())
}

fn decode_virtual_cell(
    native: &mut laztty_ghostty::RenderCells<'_>,
    col: usize,
    cell: &Cell,
    left: Option<Marker>,
) -> Option<Marker> {
    if !cell.text.starts_with(BASE) || cell.wide || cell.wide_spacer {
        return None;
    }
    let (foreground, underline) = native
        .select(u16::try_from(col).ok()?)?
        .style()?
        .placeholder_colors();
    Marker::decode(
        &cell.text,
        Colors {
            foreground,
            underline,
        },
        left,
    )
}

fn virtual_candidates(
    snapshot: &mut RenderSnapshot<'_>,
    viewport: &Viewport,
    cols: u16,
    term: &Terminal,
) -> Option<HashMap<InlineTicket, VirtualCandidate>> {
    let mut candidates = HashMap::new();
    let mut native = snapshot.rows()?;
    if let Some(preceding) = &viewport.preceding {
        mark_virtual_row(
            &mut native.next_row()?,
            -1,
            &preceding.cells,
            term,
            &mut candidates,
        )?;
    }
    for (row, cells) in viewport.cells.chunks_exact(usize::from(cols)).enumerate() {
        mark_virtual_row(
            &mut native.next_row()?,
            i32::try_from(row).ok()?,
            cells,
            term,
            &mut candidates,
        )?;
    }
    Some(candidates)
}

fn project_virtual(
    viewport: &mut Viewport,
    cols: u16,
    rows: u16,
    candidates: HashMap<InlineTicket, VirtualCandidate>,
    background: Rgb,
    webviews: &mut Vec<WebviewPlacement>,
) {
    let preceding = viewport.preceding.is_some();
    // Stable order even when the native viewport returns different hash seeds.
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
    for (id, mut candidate) in candidates {
        let positioned = !candidate.cells.is_empty();
        candidate.resolve_bare();
        let p = candidate.placement;
        let Some((col, row)) = candidate.shape.origin() else {
            continue;
        };
        // Pixel offsets can move the hit region past marked cells.
        if p.offset != (0, 0) {
            continue;
        }
        // Keep page size and origin stable. Only a fragmented projection
        // needs extra wire data. Off-screen cells are clipped by the client.
        let mut occupied = Vec::new();
        if candidate
            .shape
            .rectangle(cols, rows, preceding, (p.cols, p.rows))
            .is_none()
        {
            // A partial run of bare markers alone cannot locate its missing
            // leading cells. Never shift the DOM origin to the first survivor.
            if !positioned {
                continue;
            }
            occupied.resize((usize::from(p.cols) * usize::from(p.rows)).div_ceil(8), 0u8);
            for &(_, _, index) in &candidate.cells {
                occupied[index / 8] |= 1 << (index % 8);
            }
        }
        webviews.push(WebviewPlacement {
            occupied,
            id: id.as_str().to_owned(),
            col,
            row,
            cols: p.cols,
            rows: p.rows,
            zindex: p.z,
            ..WebviewPlacement::default()
        });
        for (row, col, _) in candidate.cells {
            let cell = if row == -1 {
                viewport
                    .preceding
                    .as_mut()
                    .and_then(|row| row.cells.get_mut(col))
            } else {
                usize::try_from(row)
                    .ok()
                    .and_then(|row| viewport.cells.get_mut(row * usize::from(cols) + col))
            };
            if let Some(cell) = cell {
                cell.text = SmolStr::default();
                cell.bg = background;
                cell.default_background = true;
                cell.bold = false;
                cell.italic = false;
                cell.underline = None;
                cell.strikeout = false;
            }
        }
    }
}

#[cfg(test)]
std::thread_local! {
    static FAST_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SLOW_FALLBACK_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_capture_counts() -> (usize, usize) {
    (
        FAST_ROWS.with(|c| c.replace(0)),
        SLOW_FALLBACK_ROWS.with(|c| c.replace(0)),
    )
}

fn append_row(
    row: &mut RenderRow<'_>,
    cols: u16,
    viewport: &mut Vec<Cell>,
    selection: &mut Vec<RangeInclusive<usize>>,
    colors: &RenderColors,
    plain: Option<PackedCell>,
    text_buffer: &mut String,
) -> Option<()> {
    let row_start = viewport.len();
    if append_row_fast(row, cols, viewport, colors, plain, text_buffer)? {
        #[cfg(test)]
        FAST_ROWS.with(|c| c.set(c.get() + 1));
    } else {
        #[cfg(test)]
        SLOW_FALLBACK_ROWS.with(|c| c.set(c.get() + 1));
        append_row_slow(row, viewport, colors, text_buffer)?;
    }
    adjust_row_selection(row, row_start, viewport, selection);
    Some(())
}

fn append_row_fast(
    row: &mut RenderRow<'_>,
    cols: u16,
    viewport: &mut Vec<Cell>,
    colors: &RenderColors,
    plain: Option<PackedCell>,
    text_buffer: &mut String,
) -> Option<bool> {
    let Some((raw_cells, mut cells)) = row.raw_and_lazy_cells(cols) else {
        return Some(false);
    };
    let default_fg = colors.foreground();
    let default_bg = colors.background();
    let unstyled = CachedStyle::unstyled(default_fg);
    let blank = unstyled.into_cell(None, CellWidth::Narrow, SmolStr::default(), default_bg);
    // Style IDs are local to Ghostty's native page; scope this cache to one row.
    let mut style_cache = RowStyleCache::default();
    for (col, raw) in raw_cells.enumerate() {
        if Some(raw) == plain {
            viewport.push(blank.clone());
            continue;
        }
        let Some(decoded) = raw.decode(colors) else {
            viewport.push(display_cell(
                &cells.select(col as u16)?,
                colors,
                text_buffer,
            ));
            continue;
        };
        let style = match decoded.style_id {
            Some(id) => match style_cache.get(id) {
                Some(cached) => cached,
                None => {
                    let resolved = match cells.select(col as u16)?.style() {
                        Some(style) => CachedStyle::resolve(&style, colors),
                        None => unstyled,
                    };
                    style_cache.insert(id, resolved);
                    resolved
                }
            },
            None => unstyled,
        };
        let (bg_override, text) = match decoded.content {
            CellContent::Background(bg) => (bg, SmolStr::default()),
            CellContent::Codepoint(cp) => (
                None,
                if style.visible {
                    codepoint_text(cp)
                } else {
                    SmolStr::default()
                },
            ),
            CellContent::Grapheme => (
                None,
                if style.visible {
                    cell_text(&cells.select(col as u16)?, text_buffer)
                } else {
                    SmolStr::default()
                },
            ),
        };
        viewport.push(style.into_cell(bg_override, decoded.width, text, default_bg));
    }
    Some(true)
}

fn append_row_slow(
    row: &mut RenderRow<'_>,
    viewport: &mut Vec<Cell>,
    colors: &RenderColors,
    text_buffer: &mut String,
) -> Option<()> {
    let mut cells = row.cells()?;
    while let Some(cell) = cells.next_cell() {
        viewport.push(display_cell(&cell, colors, text_buffer));
    }
    Some(())
}

fn adjust_row_selection(
    row: &RenderRow<'_>,
    row_start: usize,
    viewport: &mut [Cell],
    selection: &mut Vec<RangeInclusive<usize>>,
) {
    if let Some(range) = row.selection() {
        let mut start = row_start + usize::from(*range.start());
        let mut end = row_start + usize::from(*range.end());
        if start > row_start && viewport[start].wide_spacer && viewport[start - 1].wide {
            start -= 1;
        }
        if end + 1 < viewport.len() && viewport[end].wide {
            end += 1;
        }
        selection.push(start..=end);
    }
}

fn codepoint_text(cp: u32) -> SmolStr {
    if cp == 0 || cp == b' ' as u32 || cp == KITTY_PLACEHOLDER as u32 {
        SmolStr::default()
    } else {
        match char::from_u32(cp) {
            Some(ch) => {
                let mut buf = [0; 4];
                SmolStr::new(ch.encode_utf8(&mut buf))
            }
            None => SmolStr::default(),
        }
    }
}

fn display_cell(cell: &RenderCell<'_>, colors: &RenderColors, text_buffer: &mut String) -> Cell {
    let width = cell.raw().map_or(CellWidth::Narrow, |raw| raw.width());
    let style = match cell.style() {
        Some(style) => CachedStyle::resolve(&style, colors),
        None => CachedStyle::unstyled(cell.foreground(colors.foreground())),
    };
    let text = if style.visible {
        cell_text(cell, text_buffer)
    } else {
        SmolStr::default()
    };
    style.into_cell(cell.background(), width, text, colors.background())
}

fn cell_text(cell: &RenderCell<'_>, text: &mut String) -> SmolStr {
    if cell.graphemes(text).is_none()
        || text == " "
        || text == "\0"
        || text.starts_with(KITTY_PLACEHOLDER)
    {
        SmolStr::default()
    } else {
        SmolStr::new(text.as_str())
    }
}

#[cfg(test)]
pub(super) fn capture_slow_for_test(
    terminal: &Terminal,
    screen: &Screen,
    include_preceding: bool,
) -> Option<(Vec<Cell>, Vec<RangeInclusive<usize>>)> {
    let request = include_preceding
        && screen.scroll_fraction > 0.0
        && terminal.scroll_offset() < terminal.max_scroll_offset();
    let overscan = request.then_some(Overscan { above: 1, below: 0 });
    terminal.native.with_render_snapshot(overscan, |snapshot| {
        let colors = snapshot.colors()?;
        let mut iterator = snapshot.rows()?;
        let mut viewport = Vec::new();
        let mut selection = Vec::new();
        let mut text_buffer = String::new();
        while let Some(mut row) = iterator.next_row() {
            let row_start = viewport.len();
            append_row_slow(&mut row, &mut viewport, &colors, &mut text_buffer)?;
            adjust_row_selection(&row, row_start, &mut viewport, &mut selection);
        }
        Some((viewport, selection))
    })
}

impl Terminal {
    fn collect_sized_text(&self, rows: &[i32], scroll_offset: usize) -> Vec<SizedText> {
        let mut blocks: Vec<SizedText> = Vec::new();
        let mut index = std::collections::HashMap::new();
        let viewport_start = i64::from(self.native.history_rows()) - scroll_offset as i64;
        for &y in rows {
            let Ok(screen_row) = u32::try_from(viewport_start + i64::from(y)) else {
                continue;
            };
            for x in 0..self.native.cols() {
                let Some(reference) = self.native.grid_ref(GridSpace::Screen, x, screen_row) else {
                    continue;
                };
                let Some(cell) = reference.sized_text() else {
                    continue;
                };
                if reference.style().invisible() {
                    continue;
                }
                let [dx, dy] = cell.offset;
                let origin = [i32::from(x) - i32::from(dx), y - i32::from(dy)];
                let key = (origin, cell.size, cell.fraction, cell.align, cell.text);
                let block = *index.entry(key).or_insert_with(|| {
                    let index = blocks.len();
                    blocks.push(SizedText {
                        origin,
                        size: cell.size,
                        fraction: cell.fraction,
                        align: cell.align,
                        text: cell.text.to_owned(),
                        clips: Vec::new(),
                    });
                    index
                });
                let clips = &mut blocks[block].clips;
                if let Some(last) = clips.last_mut()
                    && last.offset[1] == dy
                    && last.offset[0] + last.size[0] == dx
                {
                    last.size[0] += 1;
                } else {
                    clips.push(SizedTextClip {
                        offset: [dx, dy],
                        size: [1, 1],
                    });
                }
            }
        }
        blocks
    }

    #[cfg(test)]
    pub(crate) fn frame(&self, screen: &Screen) -> Option<Frame> {
        self.frame_with_overscan(screen, false, false)
    }

    pub(crate) fn frame_with_overscan(
        &self,
        screen: &Screen,
        include_preceding: bool,
        use_held_clear: bool,
    ) -> Option<Frame> {
        if let Some(held) = &self.hold {
            let mut frame = held.frame.clone()?;
            if !include_preceding {
                frame.omit_preceding();
            }
            let preceding = frame.preceding.is_some();
            let mut placements = self.placements_with_overscan(preceding);
            placements.extend(frame.webviews.into_iter().filter(|placement| {
                self.is_apc_virtual(&placement.id)
                    && placement.candidate(frame.cols, frame.rows, preceding)
            }));
            frame.webviews = placements;
            return Some(frame);
        }
        let request = include_preceding
            && screen.scroll_fraction > 0.0
            && self.scroll_offset() < self.max_scroll_offset();
        let overscan = request.then_some(Overscan { above: 1, below: 0 });
        self.native.with_render_snapshot(overscan, |snapshot| {
            let preceding = request && snapshot.overscan()?.above == 1;
            let cols = self.native.cols();
            let rows = self.native.rows();
            let colors = snapshot.colors()?;
            let native_cursor = snapshot.cursor()?;
            let default_bg = colors.background();
            let default_fg = colors.foreground();
            let cursor_bg = colors.cursor().unwrap_or(default_fg);
            let modes = self.native.modes();
            let input_position = native_cursor.position;
            let cursor = input_position
                .filter(|_| native_cursor.visible)
                .map(|(col, row)| Cursor {
                    row,
                    col,
                    shape: native_cursor.shape,
                    blinking: native_cursor.blinking,
                });
            let mut viewport = viewport_cells(
                snapshot,
                cols,
                rows,
                &colors,
                self.native.plain_padding_word(),
                preceding,
                self.used_text_sizing(),
            )?;
            let mut webviews = self.placements_with_overscan(preceding);
            if self.apc_virtual_active()
                && let Some(candidates) = virtual_candidates(snapshot, &viewport, cols, self)
            {
                project_virtual(
                    &mut viewport,
                    cols,
                    rows,
                    candidates,
                    default_bg,
                    &mut webviews,
                );
            }
            let (cursor, preceding_cursor) = self.copy_cursor(cursor, preceding);
            if let Some(row) = &mut viewport.preceding {
                row.cursor = preceding_cursor;
            }
            let cursor_fg = screen.cursor_foreground.unwrap_or(default_bg);
            let cursor_border = screen.cursor_border.unwrap_or(cursor_bg);
            let scroll_offset = self.scroll_offset();
            let extra_cursors = if self.copy_active() {
                Vec::new()
            } else {
                screen.multiple_cursors.resolve_for_frame(
                    &crate::multiple_cursors::ResolveContext {
                        cols,
                        rows,
                        scroll_offset,
                        main_shape: native_cursor.shape,
                        blinking: native_cursor.blinking,
                        colors: &colors,
                        default_fg,
                        default_bg,
                        cursor_fg,
                        cursor_bg,
                        cursor_border,
                        cells: &viewport.cells,
                    },
                    use_held_clear,
                )
            };
            Some(Frame {
                selection: viewport.selection,
                cursor_fg,
                cursor_bg,
                cursor_border,
                cols,
                rows,
                cells: Arc::new(viewport.cells),
                preceding: viewport.preceding,
                cursor,
                extra_cursors,
                input_position,
                title: screen.title.clone(),
                user_vars: screen.user_vars.clone(),
                directory: screen.directory.display.clone(),
                progress: screen.displayed_progress(),
                scroll_offset,
                scroll_fraction: if preceding {
                    screen.scroll_fraction
                } else {
                    0.0
                },
                default_fg,
                default_bg,
                modes,
                webviews,
                images: snapshot.images(),
                sized_text: self.collect_sized_text(&viewport.sized_rows, scroll_offset),
                row_delta: None,
                next_image_frame: None,
            })
        })
    }
}

#[cfg(test)]
#[test]
fn virtual_place_preserves_other_text_and_only_loses_overwritten_cells() {
    let mut screen = Screen::new(crate::Size::new(10, 4).unwrap()).unwrap();
    assert!(screen.ghostty.enable_apc_v2());
    screen
        .ghostty
        .write(b"\x1b_Oa=T,i=42,p=2,U=1,c=2,r=1,q=2;YQ==\x1b\\");
    screen.ghostty.write(
        "\x1b[2;3H\x1b[38;5;42;58;5;2m\u{10eeef}\u{305}\u{305}\u{10eeef}\x1b[0mX".as_bytes(),
    );
    let frame = screen.frame();
    assert_eq!(frame.webviews.len(), 1);
    let placed = &frame.webviews[0];
    assert_eq!(
        (placed.col, placed.row, placed.cols, placed.rows),
        (2, 1, 2, 1)
    );
    assert!(frame.cells[12].text.is_empty() && frame.cells[13].text.is_empty());
    assert_eq!(frame.cells[14].text, "X");
    screen.ghostty.write(b"\x1b[2;4HY");
    let frame = screen.frame();
    assert_eq!(frame.webviews[0].occupied, [1]);
    assert_eq!(frame.cells[13].text, "Y");
}

#[cfg(test)]
mod virtual_regressions {
    use super::*;
    use std::num::NonZeroU32;

    fn preview() -> Screen {
        let mut screen = Screen::new(crate::Size::new(12, 4).unwrap()).unwrap();
        assert!(screen.ghostty.enable_apc_v2());
        screen
    }

    fn register(screen: &mut Screen, id: u32, cols: u16, rows: u16) -> InlineTicket {
        screen.ghostty.write(
            format!("\x1b_Oa=T,i={id},p=1,U=1,c={cols},r={rows},z=-3,q=2;YQ==\x1b\\").as_bytes(),
        );
        screen
            .ghostty
            .apc_virtual_target(NonZeroU32::new(id).unwrap(), NonZeroU32::new(1))
            .unwrap()
            .0
    }

    fn assert_view(frame: &Frame, id: InlineTicket, at: (i32, i32), size: (u16, u16)) {
        assert_eq!(frame.webviews.len(), 1);
        let view = &frame.webviews[0];
        assert_eq!(view.id, id.as_str());
        assert_eq!((view.col, view.row), at);
        assert_eq!((view.cols, view.rows), size);
        assert_eq!(view.zindex, -3);
    }

    #[test]
    fn out_of_range_marker_cannot_make_up_for_a_hole_in_a_two_row_view() {
        let mut screen = preview();
        let id = register(&mut screen, 42, 2, 2);
        screen.ghostty.write(
            concat!(
                "\x1b[1;1H\x1b[38;5;42;58;5;1m\u{10eeef}\u{305}\u{305}\u{10eeef}",
                "\x1b[2;1H\u{10eeef}\u{30d}\u{305}\x1b[2;3H\u{10eeef}\u{30d}\u{30e}\x1b[0m",
            )
            .as_bytes(),
        );
        assert_eq!(screen.frame().webviews[0].occupied, [7]);
        // Only fill the omitted interior cell. The out-of-range marker remains.
        screen
            .ghostty
            .write("\x1b[2;2H\x1b[38;5;42;58;5;1m\u{10eeef}\u{30d}\u{30d}\x1b[0m".as_bytes());
        assert_view(&screen.frame(), id, (0, 0), (2, 2));
    }

    #[test]
    fn overwriting_a_gap_keeps_the_right_hand_run_at_its_dom_offset() {
        let mut screen = preview();
        let id = register(&mut screen, 42, 4, 1);
        screen.ghostty.write("\x1b[1;1H\x1b[38;5;42;58;5;1m\u{10eeef}\u{305}\u{305}\u{10eeef}\u{10eeef}\u{10eeef}\x1b[0m\x1b[1;2H  ".as_bytes());
        let frame = screen.frame();
        assert_view(&frame, id, (0, 0), (4, 1));
        assert_eq!(frame.webviews[0].occupied, [9]);
        screen.ghostty.write(b"\x1b[1;1HX");
        assert!(screen.frame().webviews.is_empty());
    }

    #[test]
    fn preceding_history_row_is_part_of_the_same_rectangle() {
        let mut screen = preview();
        let id = register(&mut screen, 42, 2, 2);
        screen.write_output(
            concat!(
                "\x1b[1;2H\x1b[38;5;42;58;5;1m\u{10eeef}\u{305}\u{305}\u{10eeef}",
                "\x1b[2;2H\u{10eeef}\u{30d}\u{305}\u{10eeef}\x1b[0m",
            )
            .as_bytes(),
        );
        assert_view(&screen.frame(), id, (1, 0), (2, 2));
        screen.write_output(b"\x1b[4;1H\r\n");
        screen.scroll_fraction = 0.25;
        let overscan = screen.frame_with_overscan(true);
        assert!(overscan.preceding.is_some());
        assert_view(&overscan, id, (1, -1), (2, 2));
        assert!(overscan.preceding.unwrap().cells[1].text.is_empty());
        assert_view(&screen.frame_with_overscan(false), id, (1, -1), (2, 2));
    }

    #[test]
    fn wide_cells_and_their_spacer_break_high_id_inheritance() {
        let mut screen = preview();
        let high = register(&mut screen, 0x0200_002a, 1, 1);
        let low = register(&mut screen, 42, 1, 1);
        screen.ghostty.write(
            "\x1b[1;2H\x1b[38;5;42;58;5;1m\u{10eeef}\u{305}\u{305}\u{30e}界\u{10eeef}\x1b[0m"
                .as_bytes(),
        );
        let frame = screen.frame();
        let sites: Vec<_> = frame
            .webviews
            .iter()
            .map(|v| (v.id.as_str(), v.col))
            .collect();
        assert_eq!(sites, [(high.as_str(), 1), (low.as_str(), 4)]);
        assert!(frame.cells[2].wide && frame.cells[3].wide_spacer);
        assert_eq!(frame.cells[2].text, "界");
    }

    #[test]
    fn truecolor_white_id_does_not_turn_into_a_palette_or_default_color() {
        let mut screen = preview();
        let id = register(&mut screen, 0x00ff_ffff, 2, 1);
        screen.ghostty.write(
            "\x1b[2;2H\x1b[38;2;255;255;255;58;5;1m\u{10eeef}\u{305}\u{305}\u{10eeef}\x1b[0m"
                .as_bytes(),
        );
        assert_view(&screen.frame(), id, (1, 1), (2, 1));
    }

    #[test]
    fn synchronized_output_keeps_the_previous_virtual_geometry_until_release() {
        let mut screen = preview();
        assert!(!screen.ghostty.apc_virtual_active());
        assert!(!screen.ghostty.is_apc_virtual("arbitrary"));
        let id = register(&mut screen, 42, 2, 1);
        assert!(screen.ghostty.apc_virtual_active());
        assert!(screen.ghostty.is_apc_virtual(id.as_str()));
        screen.write_output(
            "\x1b[2;2H\x1b[38;5;42;58;5;1m\u{10eeef}\u{305}\u{305}\u{10eeef}\x1b[0m".as_bytes(),
        );
        assert_view(&screen.frame(), id, (1, 1), (2, 1));
        let mut controls = crate::control_strings::ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[?2026h\x1b[2;3HX");
        assert_view(&screen.frame(), id, (1, 1), (2, 1));
        controls.advance(&mut screen, b"\x1b[?2026l");
        assert_eq!(screen.frame().webviews[0].occupied, [1]);
        controls.advance(&mut screen, b"\x1b_Oa=d,d=I,i=42\x1b\\");
        assert!(!screen.ghostty.apc_virtual_active());
        assert!(!screen.ghostty.is_apc_virtual(id.as_str()));
    }

    #[test]
    fn exiting_alternate_screen_forgets_its_virtual_placements() {
        let mut screen = preview();
        screen.ghostty.write(b"\x1b[?1049h");
        let id = register(&mut screen, 42, 1, 1);
        let marker = "\x1b[2;2H\x1b[38;5;42;58;5;1m\u{10eeef}\x1b[0m";
        screen.ghostty.write(marker.as_bytes());
        assert_view(&screen.frame(), id, (1, 1), (1, 1));
        screen.ghostty.write(b"\x1b[?1049l");
        screen.ghostty.write(marker.as_bytes());
        assert!(screen.frame().webviews.is_empty());
        assert!(screen.ghostty.apc_document(id.as_str()).is_none());
        screen.ghostty.write(b"\x1b[?1049h");
        screen.ghostty.write(marker.as_bytes());
        assert!(screen.frame().webviews.is_empty());
    }
}
