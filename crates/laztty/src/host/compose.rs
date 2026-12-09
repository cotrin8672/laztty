mod images;
mod split;

use super::{
    Host,
    pointer::fraction_pixels,
    split_motion::{PanePixels, SplitFrame},
    webview::WebViewCells,
};
use crate::input_state::Blink;
use anyhow::Result;
use images::ComposedImages;
use laztty_core::{Cell, CommandResultMark, Cursor, Frame, Rgb};
use laztty_render::{
    CursorAnimation, GridPlacement, PaneBackground, PaneFocus, PositionedBackground, Renderer,
    ScrolledPane,
};
use laztty_session::{PaneId, PanePlacement, PaneRect};
use split::SplitPaint;
use std::time::{Duration, Instant};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    window::Window,
};

pub(crate) struct Viewport {
    pub body: GridPlacement,
    pub cell_size: (u32, u32),
    pub grid: (u16, u16),
    pub active: PaneId,
    pub split_color: Option<Rgb>,
    pub cards: bool,
}

pub(crate) struct PaintCursor {
    pub focused: bool,
    pub composing: bool,
    pub blink_rate: u32,
    pub compose_color: Option<Rgb>,
    pub animate: bool,
    pub copy_mode: bool,
    pub pin_copy_cursor: bool,
    pub frame_interval: Duration,
}

impl PaintCursor {
    fn animation(&self, pane: PaneId, frame: &Frame, positioned: bool) -> Option<CursorAnimation> {
        let allowed = self.animate
            && self.focused
            && !self.composing
            && (self.copy_mode
                || (!positioned && frame.scroll_offset == 0 && frame.scroll_fraction == 0.));
        let has_cursor = frame.cursor.is_some() || !frame.extra_cursors.is_empty();
        (allowed && has_cursor).then(|| CursorAnimation {
            pane,
            cursor: frame.cursor,
            extra_cursors: frame.extra_cursors.clone(),
            frame_interval: self.frame_interval,
        })
    }
}

pub(crate) struct ComposedFrame {
    frame: Frame,
    active: PaneId,
    inactive_cursors: Vec<(Cursor, Rgb)>,
    focus: Option<PaneFocus>,
    scrolled: Vec<ScrolledPane>,
    images: ComposedImages,
    split: SplitPaint,
}

impl ComposedFrame {
    pub(crate) fn paint(
        mut self,
        renderer: &mut Renderer,
        window: &Window,
        blink: &mut Blink,
        cursor: PaintCursor,
    ) -> Result<bool> {
        renderer.set_pane_focus(self.focus);
        let mut active = self.scrolled.iter_mut().find(|pane| pane.active);
        let splitting = !self.split.backgrounds.is_empty();
        let positioned = splitting || active.is_some();
        let mut caret_grid = renderer.grid_placement();
        if cursor.pin_copy_cursor
            && let Some(pane) = &mut active
        {
            pane.cursor_position = viewport_cursor_position(pane, caret_grid, renderer.cell_size());
        }
        let (frame, caret, clip) = if let Some(active) = self.split.active {
            let pane = &mut self.split.panes[active];
            caret_grid.origin = pane.origin;
            let caret = pane.frame.input_position;
            (&mut pane.frame, caret, Some(pane.clip))
        } else {
            caret_grid.origin.1 += active.as_ref().map_or(0, |pane| pane.offset as i32);
            let caret = self.frame.input_position;
            (
                active.map_or(&mut self.frame, |pane| &mut pane.frame),
                caret,
                None,
            )
        };
        if let Some((col, row)) = caret {
            let cells = renderer.cell_size();
            let (x, y) = caret_grid.cell_pixel((col.into(), row.into()), cells);
            let point = (x as i32, y as i32);
            if clip.is_none()
                || (PanePixels {
                    origin: caret_grid.origin,
                    clip,
                })
                .contains(point)
            {
                window.set_ime_cursor_area(
                    PhysicalPosition::new(point.0, point.1),
                    PhysicalSize::<u32>::from(cells),
                );
            }
        }
        let animation = if splitting {
            None
        } else {
            cursor.animation(self.active, frame, positioned)
        };
        let position = frame
            .cursor
            .filter(|c| cursor.focused && c.blinking && !cursor.composing && cursor.blink_rate > 0)
            .map(|c| (c.col, c.row))
            .or_else(|| {
                frame
                    .extra_cursors
                    .first()
                    .filter(|c| {
                        cursor.focused && c.blinking && !cursor.composing && cursor.blink_rate > 0
                    })
                    .map(|c| (c.col, c.row))
            });
        blink.sync(Instant::now(), position, cursor.blink_rate);
        if !blink.visible {
            frame.cursor = None;
            frame.extra_cursors.retain(|c| !c.blinking);
        }
        if cursor.composing
            && let Some(color) = cursor.compose_color
        {
            frame.cursor_bg = color;
            frame.cursor_border = color;
        }
        if splitting {
            return Ok(renderer.paint_with_split(
                &self.frame,
                cursor.focused,
                &self.inactive_cursors,
                &self.scrolled,
                &self.images.placements,
                self.split.layers(),
            )?);
        }
        Ok(renderer.paint_with_animated_cursor(
            &self.frame,
            cursor.focused,
            &self.inactive_cursors,
            &self.scrolled,
            &self.images.placements,
            animation,
        )?)
    }
}

pub(crate) fn body_grid(renderer: &Renderer, (width, height): (u32, u32)) -> GridPlacement {
    let footer = renderer
        .reserved_height()
        .saturating_sub(renderer.content_top());
    GridPlacement {
        viewport: (
            width.saturating_sub(renderer.card_inset()),
            height
                .saturating_sub(footer)
                .saturating_sub(renderer.card_inset()),
        ),
        ..renderer.grid_placement()
    }
}

/// Compose the same cell, image, cursor and scroll layers for every source of pane frames.
/// Local surfaces use the same pane snapshot and scroll phase as the renderer.
pub(crate) fn compose_viewport(
    viewport: Viewport,
    mut frames: Vec<(PanePlacement, Frame)>,
    split: Option<&SplitFrame>,
    scroll_enabled: impl Fn(PaneId) -> bool,
    mut place_surfaces: impl FnMut(PaneId, &Frame, u32),
) -> ComposedFrame {
    let mut images = ComposedImages::default();
    let mut scrolled = Vec::new();
    let mut split_paint = SplitPaint::default();
    let cell_size = viewport.cell_size;
    let mut retiring = split
        .and_then(SplitFrame::retiring_pane)
        .map(|(pane, frame, opacity)| {
            let mut frame = frame.clone();
            frame.cursor = None;
            frame.extra_cursors.clear();
            frame.input_position = None;
            frame.next_image_frame = None;
            ((pane, frame), opacity)
        });
    let panes = frames.iter_mut().map(|pane| (pane, None)).chain(
        retiring
            .as_mut()
            .map(|(pane, opacity)| (pane, Some(*opacity))),
    );
    for ((placement, frame), fade) in panes {
        let pane_images = std::mem::take(&mut frame.images);
        let deadline = frame.next_image_frame.take();
        let offset =
            if frame.preceding.is_some() && (fade.is_some() || scroll_enabled(placement.id)) {
                fraction_pixels(frame.scroll_fraction, cell_size.1)
            } else {
                0
            };
        let active = placement.id == viewport.active;
        let scrolling = (offset != 0)
            .then(|| scroll_pane(*placement, frame, offset, active))
            .flatten();
        let offset = scrolling.as_ref().map_or(0, |pane| pane.offset);
        if fade.is_none() {
            place_surfaces(placement.id, frame, offset);
        }
        let moving = split.and_then(|split| split.pane(placement.id));
        let geometry = moving
            .unwrap_or_else(|| PanePixels::for_placement(viewport.body, placement.rect, cell_size));
        if let Some(opacity) = fade {
            split_paint.fading = geometry.clip.map(|clip| laztty_render::PaneFade {
                pane: placement.id,
                clip,
                opacity,
            });
        }
        images.append_pane(
            geometry,
            cell_size,
            placement.id,
            offset,
            pane_images,
            deadline,
        );
        if let Some(pixels) = moving {
            split_paint.push_pane(frame, scrolling, pixels, active, cell_size.1);
        } else {
            // The card compositor needs the complete set of visible surfaces,
            // including siblings whose text remains in the stationary grid.
            if viewport.cards
                && split.is_some()
                && let Some(clip) = geometry.clip
            {
                split_paint.backgrounds.push(PositionedBackground {
                    clip,
                    color: frame.default_bg,
                    active,
                });
            }
            if let Some(pane) = scrolling {
                scrolled.push(pane);
            }
        }
    }
    let mut composed = compose_frames(
        viewport.grid,
        viewport.active,
        frames,
        viewport.split_color,
        split,
        viewport.cards,
    );
    if let Some(split) = split.filter(|_| !viewport.cards) {
        split_paint.push_dividers(
            split,
            composed.frame.default_bg,
            viewport
                .split_color
                .unwrap_or(composed.frame.default_fg * 0.66),
        );
    }
    composed.scrolled = scrolled;
    composed.images = images;
    composed.split = split_paint;
    composed
}

impl Host {
    pub(super) fn status_line_visible(&self) -> bool {
        self.options.show_status_line || self.session.tab_count() > 1
    }

    pub(super) fn body_grid(&self, client: (u32, u32)) -> GridPlacement {
        body_grid(&self.renderer, client)
    }

    /// Active-pane overlays have already been applied before stitching.
    fn compose_panes(
        &self,
        active: Frame,
        split: Option<&SplitFrame>,
    ) -> (ComposedFrame, Vec<WebViewCells>) {
        let placements = self.session.visible();
        let active_id = self.session.active_id();
        let mut active = Some(active);
        let frames = placements
            .into_iter()
            .filter_map(|placement| {
                let frame = if let Some(source) =
                    split.and_then(|split| split.source_frame(placement.id))
                {
                    if placement.id != active_id {
                        self.session.session(placement.id)?.acknowledge_redraw();
                    }
                    source.clone()
                } else if placement.id == active_id {
                    active.take()?
                } else {
                    let session = self.session.session(placement.id)?;
                    let overscan = self.scroll_phase_enabled(placement.id);
                    let mut frame = if self.hover_pane == Some(placement.id)
                        && let Some((col, row)) = self.hover_cell
                        && !self.dragging
                        && self.app_button.is_none()
                    {
                        session.displayed_frame_at_pointer(col, row, overscan).0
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
        let composed = compose_viewport(
            Viewport {
                cards: self.renderer.card_inset() != 0,
                body: self.body_grid((self.size.0, self.size.1)),
                cell_size: self.renderer.cell_size(),
                grid: self.grid_cells,
                active: active_id,
                split_color: self.options.palette.split,
            },
            frames,
            split,
            |pane| self.scroll_phase_enabled(pane),
            |pane, frame, offset| {
                self.append_webview_cells(
                    pane,
                    &frame.webviews,
                    frame.inline_anchor,
                    offset,
                    &mut webview_cells,
                );
            },
        );
        (composed, webview_cells)
    }

    pub(super) fn paint_panes(
        &mut self,
        mut active: Frame,
        split: Option<&SplitFrame>,
    ) -> Result<bool> {
        let active_id = self.session.active_id();
        let edge = self.copy_scroll_edge(active_id);
        if let Some(cursor) = edge {
            active.cursor = Some(cursor);
        }
        let (mut composed, webview_cells) = self.compose_panes(active, split);
        self.place_webview_in_cells((self.size.0, self.size.1), webview_cells, split);
        let frame = &mut composed.frame;
        if let Some(message) = self
            .config_error
            .as_ref()
            .or(self.webview_error.as_ref())
            .or(self.user_var_error.as_ref())
        {
            let start = frame.cells.len().saturating_sub(usize::from(frame.cols));
            for (cell, c) in frame.cells[start..]
                .iter_mut()
                .zip(message.chars().chain(std::iter::repeat(' ')))
            {
                cell.text.clear();
                cell.text.push(c);
                cell.fg = laztty_core::Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                };
                cell.bg = laztty_core::Rgb {
                    r: 115,
                    g: 37,
                    b: 46,
                };
                cell.default_background = false;
                cell.wide_spacer = false;
            }
        }
        let next_image_frame = composed.images.next_frame;
        let animate = self.animations_enabled
            && self.scroll_phase_enabled(active_id)
            && (!self.copy_mode || !self.wheel_moves_pane(active_id))
            && self.split_transition.is_none();
        let frame_interval = self.frame_interval();
        let leader = self.focused
            && self.options.palette.compose_cursor.is_some()
            && self.shortcuts.borrow().leader_is_active(Instant::now())
            && !self.webview_focused();
        let presented = composed.paint(
            &mut self.renderer,
            &self.window,
            &mut self.blink,
            PaintCursor {
                animate,
                copy_mode: self.copy_mode,
                pin_copy_cursor: edge.is_some(),
                frame_interval,
                focused: self.focused,
                composing: self.keyboard.composing || leader,
                blink_rate: self.options.blink_rate,
                compose_color: self.options.palette.compose_cursor,
            },
        )?;
        if presented {
            self.publish_webview_hits();
            self.scroll_pending = self.wheel_step.is_some();
        }
        let now = Instant::now();
        let interval = self.frame_interval();
        self.finish_wheel_frame(presented, now);
        self.image_deadline = next_image_frame.map(|deadline| deadline.max(now + interval));
        self.apply_socket_focus();
        Ok(presented)
    }

    pub(super) fn color_frame_selection(&self, frame: &mut Frame) {
        color_frame_selection(frame, &self.options.palette);
    }
}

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
    color(&mut frame.cells, &frame.selection);
    if let Some(preceding) = &mut frame.preceding {
        color(&mut preceding.cells, &preceding.selection);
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
    let mut command_results = std::mem::take(&mut frame.command_results);
    for mark in &mut command_results {
        mark.row += 1;
    }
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
        cells,
        rows,
        selection,
        command_results,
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
    frame.cells = vec![blank_cell(frame.default_fg, frame.default_bg); count];
    Some(ScrolledPane {
        rect: [pane.rect.x, pane.rect.y, pane.rect.w, pane.rect.h],
        offset,
        active,
        cursor_position: None,
        frame: moving,
    })
}

fn viewport_cursor_position(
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

fn place_sized_text(blocks: &mut Vec<laztty_core::SizedText>, pane: PaneRect, grid: (u16, u16)) {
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

fn compose_frames(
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
    let blank = blank_cell(output.default_fg, output.default_bg);
    let original_size = (output.cols, output.rows);
    let mut original_cells = std::mem::replace(
        &mut output.cells,
        vec![blank; usize::from(grid.0) * usize::from(grid.1)],
    );
    let original_selection = std::mem::take(&mut output.selection);
    output.command_results = place_command_results(
        std::mem::take(&mut output.command_results),
        placement.rect,
        grid,
    )
    .collect();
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
    let mut occupied = vec![false; output.cells.len()];
    blit(
        &mut output,
        &mut occupied,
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
            &mut occupied,
            &mut frame.cells,
            (frame.cols, frame.rows),
            &frame.selection,
            placement.rect,
        );
        output.command_results.extend(place_command_results(
            frame.command_results,
            placement.rect,
            grid,
        ));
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
            output.cells[index].text.push(glyph);
            output.cells[index].fg = separator;
        }
    }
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

fn place_command_results(
    marks: Vec<CommandResultMark>,
    rect: PaneRect,
    grid: (u16, u16),
) -> impl Iterator<Item = CommandResultMark> {
    marks.into_iter().filter_map(move |mut mark| {
        let (col, row) = place_cell(mark.col, mark.row.try_into().ok()?, rect, grid)?;
        mark.col = col;
        mark.row = i32::from(row);
        Some(mark)
    })
}

fn blit(
    output: &mut Frame,
    occupied: &mut [bool],
    cells: &mut [Cell],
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
        output.cells[target..target + count].swap_with_slice(&mut cells[start..start + count]);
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
pub(crate) mod tests;
