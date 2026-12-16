#![forbid(unsafe_code)]

use super::Terminal;
use crate::{
    Cell, Cursor, Frame, PrecedingRow, Screen, SizedText, SizedTextClip, SmolStr, Underline,
};
use laztty_ghostty::{
    CellContent, CellWidth, GridSpace, Overscan, PackedCell, RenderCell, RenderColors, RenderRow,
    RenderSnapshot, Rgb, Style, StyleId,
};
use std::ops::RangeInclusive;
use std::sync::Arc;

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
    if cp == 0 || cp == b' ' as u32 || cp == 0x10EEEE {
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
    let (style, mut fg) = match cell.style() {
        Some(style) => (style, style.foreground_color(colors)),
        None => (Default::default(), cell.foreground(colors.foreground())),
    };
    let inverse = style.inverse();
    let visible = !style.invisible();
    let bg = cell.background();
    let bg_set = bg.is_some();
    let mut bg = bg.unwrap_or_else(|| colors.background());
    if style.faint() {
        fg = fg * 0.66;
    }
    if inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    Cell {
        text: if visible {
            cell_text(cell, text_buffer)
        } else {
            SmolStr::default()
        },
        fg,
        bg,
        default_background: !inverse && !bg_set,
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
        wide: width == CellWidth::Wide,
        wide_spacer: matches!(width, CellWidth::SpacerTail | CellWidth::SpacerHead),
    }
}

fn cell_text(cell: &RenderCell<'_>, text: &mut String) -> SmolStr {
    if cell.graphemes(text).is_none() || text == " " || text == "\0" || text.starts_with('􎻮') {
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
            frame.webviews = self.placements_with_overscan(frame.preceding.is_some());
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
                webviews: self.placements_with_overscan(preceding),
                images: snapshot.images(),
                sized_text: self.collect_sized_text(&viewport.sized_rows, scroll_offset),
                next_image_frame: None,
            })
        })
    }
}
