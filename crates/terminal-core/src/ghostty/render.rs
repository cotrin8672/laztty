#![forbid(unsafe_code)]

use super::Terminal;
use crate::{Cell, Cursor, Frame, PrecedingRow, Screen, Underline};
use laztty_ghostty::{CellWidth, Overscan, RenderCell, RenderColors, RenderRow, RenderSnapshot};
use std::ops::RangeInclusive;

struct Viewport {
    cells: Vec<Cell>,
    selection: Vec<RangeInclusive<usize>>,
    preceding: Option<PrecedingRow>,
}

fn viewport_cells(
    snapshot: &mut RenderSnapshot<'_>,
    cols: u16,
    rows: u16,
    colors: &RenderColors,
    preceding: bool,
) -> Option<Viewport> {
    let mut iterator = snapshot.rows()?;
    let len = usize::from(cols) * usize::from(rows);
    let mut viewport = Vec::with_capacity(len);
    let mut selection = Vec::new();
    let mut text_buffer = String::new();
    let preceding = if preceding {
        let mut result = PrecedingRow {
            cells: Vec::with_capacity(usize::from(cols)),
            selection: Vec::new(),
            cursor: None,
        };
        append_row(
            &mut iterator.next_row()?,
            &mut result.cells,
            &mut result.selection,
            colors,
            &mut text_buffer,
        )?;
        Some(result)
    } else {
        None
    };
    while let Some(mut row) = iterator.next_row() {
        append_row(
            &mut row,
            &mut viewport,
            &mut selection,
            colors,
            &mut text_buffer,
        )?;
    }
    (viewport.len() == len).then_some(Viewport {
        cells: viewport,
        selection,
        preceding,
    })
}

fn append_row(
    row: &mut RenderRow<'_>,
    viewport: &mut Vec<Cell>,
    selection: &mut Vec<RangeInclusive<usize>>,
    colors: &RenderColors,
    text_buffer: &mut String,
) -> Option<()> {
    let row_start = viewport.len();
    let mut cells = row.cells()?;
    while let Some(cell) = cells.next_cell() {
        viewport.push(display_cell(&cell, colors, text_buffer));
    }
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
    Some(())
}

fn display_cell(cell: &RenderCell<'_>, colors: &RenderColors, text_buffer: &mut String) -> Cell {
    let width = cell.raw().map_or(CellWidth::Narrow, |raw| raw.width());
    let style = cell.style().unwrap_or_default();
    let inverse = style.inverse();
    let visible = !style.invisible();
    let mut fg = cell.foreground(colors.foreground());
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
            String::new()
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

fn cell_text(cell: &RenderCell<'_>, text: &mut String) -> String {
    if cell.graphemes(text).is_none() || text == " " || text.starts_with('􎻮') {
        String::new()
    } else {
        text.clone()
    }
}

impl Terminal {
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
        self.with_render_snapshot(overscan, |snapshot| {
            let preceding = request && snapshot.overscan()?.above == 1;
            let cols = self.cols();
            let rows = self.rows();
            let colors = snapshot.colors()?;
            let native_cursor = snapshot.cursor()?;
            let default_bg = colors.background();
            let default_fg = colors.foreground();
            let cursor_bg = colors.cursor().unwrap_or(default_fg);
            let modes = self.modes();
            let input_position = native_cursor.position;
            let cursor = input_position
                .filter(|_| native_cursor.visible)
                .map(|(col, row)| Cursor {
                    row,
                    col,
                    shape: native_cursor.shape,
                    blinking: native_cursor.blinking,
                });
            let mut viewport = viewport_cells(snapshot, cols, rows, &colors, preceding)?;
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
                cells: viewport.cells,
                preceding: viewport.preceding,
                cursor,
                extra_cursors,
                input_position,
                title: screen.title.clone(),
                user_vars: screen.user_vars.clone(),
                directory: screen.directory.display.clone(),
                progress: screen.displayed_progress(),
                command_results: self.visible_command_results(preceding),
                scroll_offset,
                scroll_fraction: if preceding {
                    screen.scroll_fraction
                } else {
                    0.0
                },
                default_fg,
                default_bg,
                modes,
                inline_anchor: self.inline_anchor_for_frame(),
                webviews: self.placements_with_overscan(preceding),
                images: snapshot.images(),
                next_image_frame: None,
            })
        })
    }
}
