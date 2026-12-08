#![forbid(unsafe_code)]

use super::{
    Terminal,
    grid::GridSpace,
    render_state::{GraphemeRead, RenderCell, RenderRow, RenderSnapshot, style_color},
};
use crate::{
    Cell, Cursor, CursorShape, Frame, PrecedingRow, Rgb, Screen, SizedText, SizedTextClip,
    Underline, UnderlineStyle,
};
use ghostty_vt_rs_sys as vt;
use std::ops::RangeInclusive;

struct Viewport {
    cells: Vec<Cell>,
    selection: Vec<RangeInclusive<usize>>,
    preceding: Option<PrecedingRow>,
    sized_rows: Vec<i32>,
}

impl RenderSnapshot<'_> {
    fn viewport_cells(
        &mut self,
        cols: u16,
        rows: u16,
        colors: &vt::RenderStateColors,
        preceding: bool,
    ) -> Option<Viewport> {
        let mut iterator = self.rows()?;
        let len = usize::from(cols) * usize::from(rows);
        let mut viewport = Vec::with_capacity(len);
        let mut selection = Vec::new();
        let mut text_buffer = Vec::new();
        let mut sized_rows = Vec::new();
        let preceding = if preceding {
            let mut result = PrecedingRow {
                cells: Vec::with_capacity(usize::from(cols)),
                selection: Vec::new(),
                cursor: None,
            };
            let mut row = iterator.next_row()?;
            if row.raw().is_some_and(|raw| raw.has_sized_text()) {
                sized_rows.push(-1);
            }
            append_row(
                &mut row,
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
            if row.raw().is_some_and(|raw| raw.has_sized_text()) {
                sized_rows.push((viewport.len() / usize::from(cols)) as i32);
            }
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
            sized_rows,
        })
    }
}

fn append_row(
    row: &mut RenderRow<'_>,
    viewport: &mut Vec<Cell>,
    selection: &mut Vec<RangeInclusive<usize>>,
    colors: &vt::RenderStateColors,
    text_buffer: &mut Vec<u8>,
) -> Option<()> {
    let row_start = viewport.len();
    let mut cells = row.cells()?;
    while let Some(cell) = cells.next_cell() {
        viewport.push(cell.display(colors, text_buffer));
    }
    if let Some(range) = row.selection() {
        let mut start = row_start + usize::from(range.start_x);
        let mut end = row_start + usize::from(range.end_x);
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

impl RenderCell<'_> {
    fn display(&self, colors: &vt::RenderStateColors, text_buffer: &mut Vec<u8>) -> Cell {
        let width = self.raw().width();
        let style = self.style().unwrap_or_default();
        let fg = self.foreground(colors.foreground);
        let bg = self.background();
        let bg_set = bg.is_some();
        let flag = |flag| style.flags & flag != 0;
        let inverse = flag(vt::STYLE_FLAG_INVERSE);
        let visible = !flag(vt::STYLE_FLAG_INVISIBLE);
        let mut fg = from_vt_rgb(fg);
        let mut bg = from_vt_rgb(bg.unwrap_or(colors.background));
        if flag(vt::STYLE_FLAG_FAINT) {
            fg = fg * 0.66;
        }
        if inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let underline =
            match u32::from(style.flags & vt::STYLE_UNDERLINE_MASK) >> vt::STYLE_UNDERLINE_SHIFT {
                vt::SgrUnderline::SINGLE => Some(UnderlineStyle::Single),
                vt::SgrUnderline::DOUBLE => Some(UnderlineStyle::Double),
                vt::SgrUnderline::CURLY => Some(UnderlineStyle::Curly),
                vt::SgrUnderline::DOTTED => Some(UnderlineStyle::Dotted),
                vt::SgrUnderline::DASHED => Some(UnderlineStyle::Dashed),
                _ => None,
            };
        Cell {
            text: if visible {
                self.cell_text(text_buffer)
            } else {
                String::new()
            },
            fg,
            bg,
            default_background: !inverse && !bg_set,
            bold: flag(vt::STYLE_FLAG_BOLD),
            italic: flag(vt::STYLE_FLAG_ITALIC),
            underline: underline.filter(|_| visible).map(|style_kind| Underline {
                style: style_kind,
                color: style_color(style.underline_color, &colors.palette).map(from_vt_rgb),
            }),
            strikeout: visible && flag(vt::STYLE_FLAG_STRIKETHROUGH),
            wide: width == vt::CellWide::WIDE,
            wide_spacer: matches!(width, vt::CellWide::SPACER_TAIL | vt::CellWide::SPACER_HEAD),
        }
    }

    fn cell_text(&self, scratch: &mut Vec<u8>) -> String {
        let mut small = [0; 32];
        let bytes = match self.graphemes(&mut small) {
            GraphemeRead::Written(len) => &small[..len],
            GraphemeRead::NeedsSpace(len) => {
                scratch.resize(len, 0);
                let GraphemeRead::Written(len) = self.graphemes(scratch) else {
                    return String::new();
                };
                &scratch[..len]
            }
            _ => return String::new(),
        };
        // Kitty's virtual placement marker and combining marks are image
        // metadata. The cell still contributes its background and selection.
        if bytes == b" " || bytes == b"\0" || bytes.starts_with("\u{10eeee}".as_bytes()) {
            String::new()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

fn from_vt_rgb(vt::ColorRgb { r, g, b }: vt::ColorRgb) -> Rgb {
    Rgb { r, g, b }
}

pub(super) fn to_vt_rgb(Rgb { r, g, b }: Rgb) -> vt::ColorRgb {
    vt::ColorRgb { r, g, b }
}

impl Terminal {
    fn collect_sized_text(&self, rows: &[i32]) -> Vec<SizedText> {
        let mut blocks: Vec<SizedText> = Vec::new();
        let mut index = std::collections::HashMap::new();
        for &y in rows {
            let viewport_start = i64::from(self.history_rows()) - self.scroll_offset() as i64;
            let Some(screen_row) = u32::try_from(viewport_start + i64::from(y)).ok() else {
                continue;
            };
            for x in 0..self.cols() {
                let Some(reference) = self.grid_ref(GridSpace::Screen, x, screen_row) else {
                    continue;
                };
                let Some(cell) = reference.sized_text() else {
                    continue;
                };
                if reference.style().flags & vt::STYLE_FLAG_INVISIBLE != 0 {
                    continue;
                }
                let [dx, dy] = cell.offset;
                let origin = [i32::from(x) - i32::from(dx), y - i32::from(dy)];
                let key = (origin, cell.size, cell.fraction, cell.align, cell.text);
                let block = *index.entry(key).or_insert_with(|| {
                    let i = blocks.len();
                    blocks.push(SizedText {
                        origin,
                        size: cell.size,
                        fraction: cell.fraction,
                        align: cell.align,
                        text: cell.text.to_owned(),
                        clips: Vec::new(),
                    });
                    i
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
        self.frame_with_overscan(screen, false)
    }

    pub(crate) fn frame_with_overscan(
        &self,
        screen: &Screen,
        include_preceding: bool,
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
        let overscan = request.then_some(vt::RenderStateOverscan { above: 1, below: 0 });
        let mut snapshot = self.render_snapshot(overscan)?;
        let preceding = request && snapshot.overscan()?.above == 1;
        let cols = self.cols();
        let rows = self.rows();
        let colors = snapshot.colors()?;
        let native_cursor = snapshot.cursor()?;
        let default_bg = from_vt_rgb(colors.background);
        let default_fg = from_vt_rgb(colors.foreground);
        let cursor_bg = if colors.cursor_has_value {
            from_vt_rgb(colors.cursor)
        } else {
            default_fg
        };
        let modes = self.modes();
        let input_position = if native_cursor.viewport_has_value {
            Some((native_cursor.viewport_x, native_cursor.viewport_y))
        } else {
            None
        };
        let cursor = input_position
            .filter(|_| native_cursor.visible)
            .map(|(col, row)| Cursor {
                row,
                col,
                shape: match native_cursor.visual_style {
                    vt::CursorStyle::BAR => CursorShape::Beam,
                    vt::CursorStyle::UNDERLINE => CursorShape::Underline,
                    _ => CursorShape::Block,
                },
                blinking: native_cursor.blinking,
            });
        let mut viewport = snapshot.viewport_cells(cols, rows, &colors, preceding)?;
        let (cursor, preceding_cursor) = self.copy_cursor(cursor, preceding);
        if let Some(row) = &mut viewport.preceding {
            row.cursor = preceding_cursor;
        }
        Some(Frame {
            selection: viewport.selection,
            cursor_fg: screen.cursor_foreground.unwrap_or(default_bg),
            cursor_bg,
            cursor_border: screen.cursor_border.unwrap_or(cursor_bg),
            cols,
            rows,
            cells: viewport.cells,
            preceding: viewport.preceding,
            cursor,
            input_position,
            title: screen.title.clone(),
            user_vars: screen.user_vars.clone(),
            directory: screen.directory.display.clone(),
            progress: screen.displayed_progress(),
            command_results: self.visible_command_results(preceding),
            scroll_offset: self.scroll_offset(),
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
            sized_text: self.collect_sized_text(&viewport.sized_rows),
            next_image_frame: None,
        })
    }
}
