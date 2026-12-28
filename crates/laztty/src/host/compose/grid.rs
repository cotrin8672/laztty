use super::{ComposedFrame, images::ComposedImages, split::SplitPaint};
use crate::host::split_motion::SplitFrame;
use laztty_render::{GridPlacement, PaneBackground, PaneFocus, ScrolledPane};
use laztty_session::{PaneId, PanePlacement, PaneRect};
use laztty_terminal_api::{Cell, Cursor, Frame, Rgb, SmolStr};

pub(crate) fn color_frame_selection(frame: &mut Frame, palette: &crate::config::Palette) {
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
    if !frame.selection.is_empty() {
        color(
            std::sync::Arc::make_mut(&mut frame.cells).as_mut_slice(),
            &frame.selection,
        );
    }
    if let Some(preceding) = &mut frame.preceding {
        color(&mut preceding.cells, &preceding.selection);
    }
}

// One immutable backing per GUI thread. The stationary grid must not
// retain an arbitrarily large allocation after a resize. Writers use COW.
fn stationary_cells(blank: Cell, count: usize) -> std::sync::Arc<Vec<Cell>> {
    use std::{cell::RefCell, sync::Arc};
    thread_local! {
        static LAST: RefCell<Option<Arc<Vec<Cell>>>> = const { RefCell::new(None) };
    }
    if count > crate::session_frame::CELL_CACHE_BYTES / size_of::<Cell>() {
        return Arc::new(vec![blank; count]);
    }
    LAST.with_borrow_mut(|slot| {
        if let Some(cells) = slot
            && cells.len() == count
            && cells.first() == Some(&blank)
        {
            return Arc::clone(cells);
        }
        let cells = Arc::new(vec![blank; count]);
        *slot = Some(Arc::clone(&cells));
        cells
    })
}

pub(super) fn scroll_pane(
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
    let count = frame.cells.len();
    // A displayed scene usually still owns the viewport. Copy shared cells
    // directly into the moving grid and move them when we have sole ownership.
    if let Some(viewport) = std::sync::Arc::get_mut(&mut frame.cells) {
        cells.append(viewport);
    } else {
        cells.extend_from_slice(&frame.cells);
    }
    let mut selection = preceding.selection;
    selection.extend(
        frame
            .selection
            .drain(..)
            .map(|range| *range.start() + cols..=*range.end() + cols),
    );
    let mut extra_cursors = std::mem::take(&mut frame.extra_cursors);
    for extra in &mut extra_cursors {
        extra.row += 1;
    }
    let mut sized_text = std::mem::take(&mut frame.sized_text);
    for block in &mut sized_text {
        block.origin[1] += 1;
    }
    let moving = Frame {
        sized_text,
        cells: std::sync::Arc::new(cells),
        rows,
        selection,
        cursor: frame
            .cursor
            .take()
            .map(|mut cursor| {
                cursor.row += 1;
                cursor
            })
            .or(preceding.cursor),
        extra_cursors,
        input_position: frame.input_position.map(|(col, row)| (col, row + 1)),
        ..frame.clone()
    };
    // Keep the pane's stationary default background in the main grid.
    let blank = Cell::blank(frame.default_fg, frame.default_bg, true);
    frame.cells = stationary_cells(blank, count);
    Some(ScrolledPane {
        rect: [pane.rect.x, pane.rect.y, pane.rect.w, pane.rect.h],
        offset,
        active,
        cursor_position: None,
        frame: moving,
    })
}

pub(super) fn viewport_cursor_position(
    pane: &ScrolledPane,
    body: GridPlacement,
    cell: (u32, u32),
) -> Option<[f32; 2]> {
    let Cursor { col, row, .. } = pane.frame.cursor?;
    let [x, y, _, _] = pane.rect;
    // The first row in the moving grid is the preceding history row.
    let point = (
        i32::from(x) + i32::from(col),
        i32::from(y) + i32::from(row) - 1,
    );
    let (x, y) = body.cell_pixel(point, cell);
    Some([x as f32, y as f32])
}

fn place_sized_text(
    blocks: &mut Vec<laztty_terminal_api::SizedText>,
    pane: PaneRect,
    grid: (u16, u16),
) {
    let x = i32::from(pane.x);
    let y = i32::from(pane.y);
    let right = i32::from(pane.w.min(grid.0.saturating_sub(pane.x)));
    let bottom = i32::from(pane.h.min(grid.1.saturating_sub(pane.y)));
    for block in blocks.iter_mut() {
        block.clip_to([0, 0, right, bottom]);
        block.origin[0] += x;
        block.origin[1] += y;
    }
    blocks.retain(|block| !block.clips.is_empty());
}

/// Window-local workspace. Only capacity survives presentation. Never
/// retain text from a previous pane or modify an outstanding frame.
#[derive(Default)]
pub(crate) struct SplitBuffers {
    cells: Vec<Cell>,
    occupied: Vec<bool>,
}

impl SplitBuffers {
    pub(super) fn recycle(&mut self, frame: &mut Frame) {
        if let Some(cells) = std::sync::Arc::get_mut(&mut frame.cells) {
            cells.clear();
            self.cells = std::mem::take(cells);
        }
    }
}

pub(super) fn compose_frames(
    scratch: &mut SplitBuffers,
    grid: (u16, u16),
    active_id: PaneId,
    mut frames: Vec<(PanePlacement, Frame)>,
    split_color: Option<Rgb>,
    split: Option<&SplitFrame>,
    cards: bool,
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
        *scratch = SplitBuffers::default();
        return ComposedFrame {
            frame: output,
            active: active_id,
            inactive_cursors: Vec::new(),
            focus: None,
            scrolled: Vec::new(),
            images: ComposedImages::default(),
            split: SplitPaint::default(),
        };
    }
    let grid = (grid.0.max(1), grid.1.max(1));
    let blank = Cell::blank(output.default_fg, output.default_bg, true);
    let original_size = (output.cols, output.rows);
    let mut cells = std::mem::take(&mut scratch.cells);
    let len = usize::from(grid.0) * usize::from(grid.1);
    if cells.capacity() > len.saturating_mul(2) {
        cells = Vec::new();
    }
    cells.resize(len, blank);
    let mut original_cells = std::mem::replace(&mut output.cells, std::sync::Arc::new(cells));
    let original_selection = std::mem::take(&mut output.selection);
    place_sized_text(&mut output.sized_text, placement.rect, grid);
    output.cols = grid.0;
    output.rows = grid.1;
    output.cursor = output
        .cursor
        .and_then(|cursor| place_cursor(cursor, placement.rect, grid));
    output.extra_cursors = std::mem::take(&mut output.extra_cursors)
        .into_iter()
        .filter_map(|mut extra| {
            let (col, row) = place_cell(extra.col, extra.row, placement.rect, grid)?;
            extra.col = col;
            extra.row = row;
            Some(extra)
        })
        .collect();
    output.input_position = output
        .input_position
        .and_then(|(col, row)| place_cell(col, row, placement.rect, grid));
    let occupied = &mut scratch.occupied;
    occupied.clear();
    occupied.resize(len, false);
    blit(
        &mut output,
        occupied,
        &mut original_cells,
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
    for (placement, mut frame) in frames {
        place_sized_text(&mut frame.sized_text, placement.rect, grid);
        output.sized_text.append(&mut frame.sized_text);
        let PaneRect { x, y, w, h } = placement.rect;
        backgrounds.push(PaneBackground {
            rect: [x, y, w, h],
            color: frame.default_bg,
        });
        blit(
            &mut output,
            occupied,
            &mut frame.cells,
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
        for extra in frame.extra_cursors {
            if let Some((col, row)) = place_cell(extra.col, extra.row, placement.rect, grid) {
                inactive.push((
                    Cursor {
                        col,
                        row,
                        shape: extra.shape,
                        blinking: extra.blinking,
                    },
                    extra.border,
                ));
            }
        }
    }
    let separator = split_color.unwrap_or(output.default_fg * 0.66);
    let dividers = paint_dividers(&mut output, occupied, split, cards, separator);
    ComposedFrame {
        frame: output,
        active: active_id,
        inactive_cursors: inactive,
        focus: Some(PaneFocus {
            active,
            dividers,
            backgrounds,
        }),
        scrolled: Vec::new(),
        images: ComposedImages::default(),
        split: SplitPaint::default(),
    }
}

fn paint_dividers(
    output: &mut Frame,
    occupied: &[bool],
    split: Option<&SplitFrame>,
    cards: bool,
    separator: Rgb,
) -> Vec<usize> {
    let grid = (output.cols, output.rows);
    let mut dividers = Vec::new();
    for row in 0..grid.1 {
        for col in 0..grid.0 {
            let index = usize::from(row) * usize::from(grid.0) + usize::from(col);
            if occupied[index] {
                continue;
            }
            if split.is_some_and(|split| split.divider_cell(col, row)) {
                continue;
            }
            dividers.push(index);
            if cards {
                continue;
            }
            let line = |x: u16, y: u16| {
                !occupied[usize::from(y) * usize::from(grid.0) + usize::from(x)]
                    && !split.is_some_and(|split| split.divider_cell(x, y))
            };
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
            let mut utf8 = [0; 4];
            let cells = output.cells_mut();
            cells[index].text = SmolStr::new(glyph.encode_utf8(&mut utf8));
            cells[index].fg = separator;
        }
    }
    dividers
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
    cells: &mut std::sync::Arc<Vec<Cell>>,
    source: (u16, u16),
    selection: &[std::ops::RangeInclusive<usize>],
    rect: PaneRect,
) {
    if rect.x >= output.cols || rect.y >= output.rows {
        return;
    }
    let output_cols = output.cols;
    let width = rect.w.min(output_cols.saturating_sub(rect.x));
    let height = rect.h.min(output.rows.saturating_sub(rect.y));
    let output_cells = std::sync::Arc::make_mut(&mut output.cells);
    let output_selection = &mut output.selection;
    for row in 0..height {
        let target = usize::from(rect.y + row) * usize::from(output_cols) + usize::from(rect.x);
        occupied[target..target + usize::from(width)].fill(true);
        if row >= source.1 {
            continue;
        }
        let start = usize::from(row) * usize::from(source.0);
        let count = usize::from(width.min(source.0)).min(cells.len().saturating_sub(start));
        if count == 0 {
            continue;
        }
        if let Some(unique) = std::sync::Arc::get_mut(cells) {
            output_cells[target..target + count].swap_with_slice(&mut unique[start..start + count]);
        } else {
            output_cells[target..target + count].clone_from_slice(&cells[start..start + count]);
        }
        let last = &mut output_cells[target + count - 1];
        if last.wide {
            // A snapshot racing a pane resize must not draw across the divider.
            last.text = SmolStr::default();
            last.wide = false;
        }
        for range in selection {
            let from = (*range.start()).max(start);
            let through = (*range.end()).min(start + count - 1);
            if from <= through {
                output_selection.push(target + from - start..=target + through - start);
            }
        }
    }
}
