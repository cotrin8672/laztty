mod grid;
mod images;
mod split;

use super::{
    pointer::fraction_pixels,
    split_motion::{PanePixels, SplitFrame},
};
use crate::input_state::Blink;
use anyhow::Result;
pub(crate) use grid::{SplitBuffers, color_frame_selection};
use grid::{compose_frames, scroll_pane, viewport_cursor_position};
use images::ComposedImages;
use laztty_geometry::ExtentRect;
use laztty_render::{
    CursorAnimation, GridPlacement, PaintRequest, PaneFocus, PositionedBackground, Renderer,
    ScrolledPane,
};
use laztty_session::{PaneId, PanePlacement};
use laztty_terminal_api::{Cursor, Frame, Rgb, SmolStr};
use split::SplitPaint;
use std::time::{Duration, Instant};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    window::Window,
};

#[cfg(test)]
use laztty_session::PaneRect;
#[cfg(test)]
use laztty_terminal_api::Cell;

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
    pub cursor_color: Option<Rgb>,
    pub animate: bool,
    pub jump_trail: bool,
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
            jump_trail: self.jump_trail && !positioned,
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
    pub(crate) fn draw_error(&mut self, message: &str) {
        let frame = &mut self.frame;
        let start = frame.cells.len().saturating_sub(usize::from(frame.cols));
        let mut glyph = [0; 4];
        for (cell, c) in frame.cells_mut()[start..]
            .iter_mut()
            .zip(message.chars().chain(std::iter::repeat(' ')))
        {
            cell.text = SmolStr::new(c.encode_utf8(&mut glyph));
            cell.fg = laztty_terminal_api::Rgb {
                r: 255,
                g: 255,
                b: 255,
            };
            cell.bg = laztty_terminal_api::Rgb {
                r: 115,
                g: 37,
                b: 46,
            };
            cell.default_background = false;
            cell.wide_spacer = false;
        }
    }

    pub(crate) fn paint(
        mut self,
        renderer: &mut Renderer,
        window: &Window,
        blink: &mut Blink,
        cursor: PaintCursor,
        scratch: &mut SplitBuffers,
    ) -> Result<bool> {
        let combined = self.focus.is_some();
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
            (
                &mut pane.frame,
                caret,
                Some(ExtentRect::from_xywh(pane.clip)),
            )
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
        let color = if cursor.composing {
            cursor.compose_color.or(cursor.cursor_color)
        } else {
            cursor.cursor_color
        };
        if let Some(color) = color {
            frame.cursor_bg = color;
            frame.cursor_border = color;
        }
        let mut request = PaintRequest::new(&self.frame)
            .with_focused(cursor.focused)
            .with_inactive(&self.inactive_cursors)
            .with_scrolled(&self.scrolled)
            .with_images(&self.images.placements)
            .with_cursor_animation(animation);
        if splitting {
            request = request.with_split(self.split.layers());
        }
        let presented = renderer.paint(request)?;
        if combined {
            scratch.recycle(&mut self.frame);
        }
        Ok(presented)
    }
}

pub(crate) fn body_grid(renderer: &Renderer, (width, height): (u32, u32)) -> GridPlacement {
    GridPlacement {
        viewport: (
            width.saturating_sub(renderer.card_inset()),
            height.saturating_sub(renderer.card_inset()),
        ),
        ..renderer.grid_placement()
    }
}

/// Compose the same cell, image, cursor and scroll layers for every source of pane frames.
/// Local surfaces use the same pane snapshot and scroll phase as the renderer.
pub(crate) fn compose_viewport(
    scratch: &mut SplitBuffers,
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
                clip: clip.as_array(),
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
                    clip: clip.as_array(),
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
        scratch,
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

#[cfg(test)]
pub(crate) mod tests;
