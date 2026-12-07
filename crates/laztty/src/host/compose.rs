mod images;

use super::Host;
use super::multiplexer::{PaneId, PanePlacement, PaneRect};
use super::pointer::fraction_pixels;
use super::webview::WebViewCells;
use images::ComposedImages;
use laztty_core::{Cell, Cursor, Frame, Rgb};
use laztty_render::{GridPlacement, PaneBackground, PaneFocus, ScrolledPane};

pub(super) struct ComposedFrame {
    pub frame: Frame,
    pub inactive_cursors: Vec<(Cursor, Rgb)>,
    pub focus: Option<PaneFocus>,
    pub scrolled: Vec<ScrolledPane>,
    pub images: ComposedImages,
}

impl Host {
    pub(super) fn status_line_visible(&self) -> bool {
        self.options.show_status_line || self.session.tab_count() > 1
    }

    pub(super) fn body_grid(&self, (width, height): (u32, u32)) -> GridPlacement {
        let footer = self
            .renderer
            .reserved_height()
            .saturating_sub(self.renderer.content_top());
        GridPlacement {
            viewport: (width, height.saturating_sub(footer)),
            ..self.renderer.grid_placement()
        }
    }

    /// Active-pane overlays are applied before stitching, so they stay inside
    /// that pane. Cursor and IME positions leave this method in window cells.
    pub(super) fn compose_panes(&self, active: Frame) -> (ComposedFrame, Vec<WebViewCells>) {
        let placements = self.session.visible();
        let active_id = self.session.active_id();
        let mut active = Some(active);
        let frames: Vec<_> = placements
            .into_iter()
            .filter_map(|placement| {
                let frame = if placement.id == active_id {
                    active.take()?
                } else {
                    let session = self.session.session(placement.id)?;
                    let overscan = self.scroll_phase_enabled(placement.id);
                    let mut frame = if self.hover_pane == Some(placement.id)
                        && let Some((col, row)) = self.hover_cell
                        && !self.dragging
                        && self.app_button.is_none()
                    {
                        session
                            .snapshot_at_pointer_with_overscan(col, row, overscan)
                            .0
                    } else {
                        session.frame_with_overscan(overscan)
                    };
                    self.color_frame_selection(&mut frame);
                    frame
                };
                Some((placement, frame))
            })
            .collect();
        let mut webview_cells = Vec::new();
        let mut frames = frames;
        let mut scrolled = Vec::new();
        let mut images = ComposedImages::default();
        let cell_size = self.renderer.cell_size();
        let body = self.body_grid((self.size.0, self.size.1));
        for (placement, frame) in &mut frames {
            let pane_images = std::mem::take(&mut frame.images);
            let next_image_frame = frame.next_image_frame.take();
            let displacement =
                if frame.preceding.is_some() && self.scroll_phase_enabled(placement.id) {
                    fraction_pixels(frame.scroll_fraction, cell_size.1)
                } else {
                    0
                };
            let moving = (displacement != 0)
                .then(|| scroll_pane(*placement, frame, displacement, placement.id == active_id))
                .flatten();
            let displacement = moving.as_ref().map_or(0, |pane| pane.offset);
            self.append_webview_cells(
                placement.id,
                &frame.webviews,
                frame.inline_anchor,
                displacement,
                &mut webview_cells,
            );
            images.append_pane(
                body,
                cell_size,
                *placement,
                displacement,
                pane_images,
                next_image_frame,
            );
            if let Some(pane) = moving {
                scrolled.push(pane);
            }
        }
        let mut composed = compose_frames(
            self.grid_cells,
            active_id,
            frames,
            self.options.palette.split,
        );
        composed.scrolled = scrolled;
        composed.images = images;
        (composed, webview_cells)
    }

    pub(super) fn color_frame_selection(&self, frame: &mut Frame) {
        let palette = &self.options.palette;
        let color = |cells: &mut [Cell], selection: &[std::ops::RangeInclusive<usize>]| {
            for range in selection {
                for cell in &mut cells[range.clone()] {
                    std::mem::swap(&mut cell.fg, &mut cell.bg);
                    cell.fg = palette.selection_fg.unwrap_or(cell.fg);
                    cell.bg = palette.selection_bg.unwrap_or(cell.bg);
                    cell.default_background = false;
                }
            }
        };
        color(&mut frame.cells, &frame.selection);
        if let Some(preceding) = &mut frame.preceding {
            color(&mut preceding.cells, &preceding.selection);
        }
    }
}

fn scroll_pane(
    pane: PanePlacement,
    frame: &mut Frame,
    offset: u32,
    active: bool,
) -> Option<ScrolledPane> {
    let rows = frame.rows.checked_add(1)?;
    let preceding = frame.preceding.take()?;
    let cols = usize::from(frame.cols);
    if preceding.cells.len() != cols {
        return None;
    }
    let mut cells = preceding.cells;
    let normal_cells = std::mem::take(&mut frame.cells);
    let count = normal_cells.len();
    cells.extend(normal_cells);
    let mut selection = preceding.selection;
    selection.extend(
        frame
            .selection
            .drain(..)
            .map(|range| *range.start() + cols..=*range.end() + cols),
    );
    let moving = Frame {
        cells,
        rows,
        selection,
        cursor: frame.cursor.take().map(|mut cursor| {
            cursor.row += 1;
            cursor
        }),
        input_position: frame.input_position.map(|(col, row)| (col, row + 1)),
        ..frame.clone()
    };
    // Keep the pane's stationary default background in the main grid.
    frame.cells = vec![blank_cell(frame.default_fg, frame.default_bg); count];
    Some(ScrolledPane {
        rect: [pane.rect.x, pane.rect.y, pane.rect.w, pane.rect.h],
        offset,
        active,
        frame: moving,
    })
}

fn blank_cell(fg: Rgb, bg: Rgb) -> Cell {
    Cell {
        text: String::new(),
        fg,
        bg,
        default_background: true,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    }
}

fn compose_frames(
    grid: (u16, u16),
    active_id: PaneId,
    mut frames: Vec<(PanePlacement, Frame)>,
    split_color: Option<Rgb>,
) -> ComposedFrame {
    let active = frames
        .iter()
        .position(|(pane, _)| pane.id == active_id)
        .expect("active pane is visible");
    let (placement, mut output) = frames.remove(active);
    if frames.is_empty()
        && placement.rect.x == 0
        && placement.rect.y == 0
        && (placement.rect.w, placement.rect.h) == grid
        && (output.cols, output.rows) == grid
    {
        return ComposedFrame {
            frame: output,
            inactive_cursors: Vec::new(),
            focus: None,
            scrolled: Vec::new(),
            images: ComposedImages::default(),
        };
    }
    let grid = (grid.0.max(1), grid.1.max(1));
    let blank = blank_cell(output.default_fg, output.default_bg);
    let original_size = (output.cols, output.rows);
    let original_cells = std::mem::replace(
        &mut output.cells,
        vec![blank; usize::from(grid.0) * usize::from(grid.1)],
    );
    let original_selection = std::mem::take(&mut output.selection);
    output.cols = grid.0;
    output.rows = grid.1;
    output.cursor = output
        .cursor
        .and_then(|cursor| place_cursor(cursor, placement.rect, grid));
    output.input_position = output
        .input_position
        .and_then(|(col, row)| place_cell(col, row, placement.rect, grid));
    let mut occupied = vec![false; output.cells.len()];
    blit(
        &mut output,
        &mut occupied,
        &original_cells,
        original_size,
        &original_selection,
        placement.rect,
    );
    let active = [
        placement.rect.x,
        placement.rect.y,
        placement.rect.w,
        placement.rect.h,
    ];
    let mut backgrounds = Vec::with_capacity(frames.len() + 1);
    backgrounds.push(PaneBackground {
        rect: active,
        color: output.default_bg,
    });
    let mut inactive = Vec::new();
    for (placement, frame) in frames {
        let PaneRect { x, y, w, h } = placement.rect;
        backgrounds.push(PaneBackground {
            rect: [x, y, w, h],
            color: frame.default_bg,
        });
        blit(
            &mut output,
            &mut occupied,
            &frame.cells,
            (frame.cols, frame.rows),
            &frame.selection,
            placement.rect,
        );
        if let Some(cursor) = frame
            .cursor
            .and_then(|cursor| place_cursor(cursor, placement.rect, grid))
        {
            inactive.push((cursor, frame.cursor_border));
        }
    }
    let separator = split_color.unwrap_or(output.default_fg * 0.66);
    let mut dividers = Vec::new();
    for row in 0..grid.1 {
        for col in 0..grid.0 {
            let index = usize::from(row) * usize::from(grid.0) + usize::from(col);
            if occupied[index] {
                continue;
            }
            dividers.push(index);
            let line =
                |x: u16, y: u16| !occupied[usize::from(y) * usize::from(grid.0) + usize::from(x)];
            let left = col > 0 && line(col - 1, row);
            let right = col + 1 < grid.0 && line(col + 1, row);
            let up = row > 0 && line(col, row - 1);
            let down = row + 1 < grid.1 && line(col, row + 1);
            let glyph = match (left, right, up, down) {
                (true, true, true, true) => '┼',
                (false, true, true, true) => '├',
                (true, false, true, true) => '┤',
                (true, true, false, true) => '┬',
                (true, true, true, false) => '┴',
                (_, _, true, _) | (_, _, _, true) => '│',
                (true, _, _, _) | (_, true, _, _) => '─',
                _ if grid.1 == 1 => '│',
                _ => '─',
            };
            output.cells[index].text.push(glyph);
            output.cells[index].fg = separator;
        }
    }
    ComposedFrame {
        frame: output,
        inactive_cursors: inactive,
        focus: Some(PaneFocus {
            active,
            dividers,
            backgrounds,
        }),
        scrolled: Vec::new(),
        images: ComposedImages::default(),
    }
}

fn place_cell(col: u16, row: u16, rect: PaneRect, grid: (u16, u16)) -> Option<(u16, u16)> {
    if col >= rect.w || row >= rect.h {
        return None;
    }
    let (x, y) = (rect.x.saturating_add(col), rect.y.saturating_add(row));
    (x < grid.0 && y < grid.1).then_some((x, y))
}

fn place_cursor(mut cursor: Cursor, rect: PaneRect, grid: (u16, u16)) -> Option<Cursor> {
    let (col, row) = place_cell(cursor.col, cursor.row, rect, grid)?;
    cursor.col = col;
    cursor.row = row;
    Some(cursor)
}

fn blit(
    output: &mut Frame,
    occupied: &mut [bool],
    cells: &[Cell],
    source: (u16, u16),
    selection: &[std::ops::RangeInclusive<usize>],
    rect: PaneRect,
) {
    if rect.x >= output.cols || rect.y >= output.rows {
        return;
    }
    let width = rect.w.min(output.cols.saturating_sub(rect.x));
    let height = rect.h.min(output.rows.saturating_sub(rect.y));
    for row in 0..height {
        let target = usize::from(rect.y + row) * usize::from(output.cols) + usize::from(rect.x);
        occupied[target..target + usize::from(width)].fill(true);
        if row >= source.1 {
            continue;
        }
        let start = usize::from(row) * usize::from(source.0);
        let count = usize::from(width.min(source.0)).min(cells.len().saturating_sub(start));
        if count == 0 {
            continue;
        }
        output.cells[target..target + count].clone_from_slice(&cells[start..start + count]);
        let last = &mut output.cells[target + count - 1];
        if last.wide {
            // A snapshot racing a pane resize must not draw across the divider.
            last.text.clear();
            last.wide = false;
        }
        for range in selection {
            let from = (*range.start()).max(start);
            let through = (*range.end()).min(start + count - 1);
            if from <= through {
                output
                    .selection
                    .push(target + from - start..=target + through - start);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_core::{CursorShape, Modes};

    fn frame(cols: u16, rows: u16, text: &str) -> Frame {
        let white = Rgb {
            r: 255,
            g: 255,
            b: 255,
        };
        let black = Rgb { r: 0, g: 0, b: 0 };
        let cell = Cell {
            text: text.into(),
            fg: white,
            bg: black,
            default_background: true,
            bold: false,
            italic: false,
            underline: None,
            strikeout: false,
            wide: false,
            wide_spacer: false,
        };
        Frame {
            selection: Vec::new(),
            cursor_fg: black,
            cursor_bg: white,
            cursor_border: white,
            cols,
            rows,
            cells: vec![cell; usize::from(cols) * usize::from(rows)],
            cursor: Some(Cursor {
                blinking: true,
                col: 1,
                row: 0,
                shape: CursorShape::Block,
            }),
            input_position: Some((1, 0)),
            title: text.into(),
            directory: None,
            scroll_offset: 0,
            scroll_fraction: 0.,
            preceding: None,
            inline_anchor: None,
            webviews: Vec::new(),
            images: Vec::new(),
            next_image_frame: None,
            default_fg: white,
            default_bg: black,
            modes: Modes::default(),
        }
    }

    fn pane(id: PaneId, x: u16, y: u16, w: u16, h: u16) -> PanePlacement {
        PanePlacement {
            id,
            rect: PaneRect { x, y, w, h },
        }
    }

    #[test]
    fn panes_share_one_grid_with_local_cursor_and_selection_offsets() {
        let left = frame(3, 2, "L");
        let mut right = frame(4, 2, "R");
        right.selection.push(0..=2);
        let composed = compose_frames(
            (8, 2),
            2,
            vec![(pane(1, 0, 0, 3, 2), left), (pane(2, 4, 0, 4, 2), right)],
            None,
        );
        let grid = composed.frame;
        let inactive = composed.inactive_cursors;
        assert_eq!(composed.focus.as_ref().unwrap().active, [4, 0, 4, 2]);
        assert_eq!(composed.focus.as_ref().unwrap().dividers, [3, 11]);
        assert_eq!((grid.cols, grid.rows), (8, 2));
        assert_eq!(grid.cells[0].text, "L");
        assert_eq!(grid.cells[3].text, "│");
        assert_eq!(grid.cells[4].text, "R");
        assert_eq!(grid.cursor.map(|c| (c.col, c.row)), Some((5, 0)));
        assert_eq!(grid.input_position, Some((5, 0)));
        assert_eq!(grid.selection.len(), 1);
        assert_eq!(grid.selection[0], 4..=6);
        assert_eq!(inactive.len(), 1);
        assert_eq!((inactive[0].0.col, inactive[0].0.row), (1, 0));
    }

    #[test]
    fn nested_dividers_join_and_wide_cells_do_not_bleed_between_panes() {
        let mut top = frame(4, 1, "日");
        top.cells[2].wide = true;
        let composed = compose_frames(
            (8, 3),
            1,
            vec![
                (pane(1, 0, 0, 3, 1), top),
                (pane(2, 0, 2, 3, 1), frame(3, 1, "B")),
                (pane(3, 4, 0, 4, 3), frame(4, 3, "C")),
            ],
            None,
        );
        let grid = composed.frame;
        assert_eq!(grid.cells[8].text, "─");
        assert_eq!(grid.cells[11].text, "┤");
        assert_eq!(grid.cells[3].text, "│");
        assert!(grid.cells[2].text.is_empty() && !grid.cells[2].wide);
        assert_eq!(grid.cells[4].text, "C");
    }
}
