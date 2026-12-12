use super::{fraction_pixels, mouse_pixels, shifted_row};
use crate::host::{
    Host,
    dividers::{self, SplitDrag},
    pointer_capture::DragScrollTransition,
    split_motion::PanePixels,
};
use anyhow::Result;
use laztty_core::MousePixels;
use laztty_render::GridPlacement;
use laztty_session::{PaneId, PanePlacement, PaneRect};
use std::time::Instant;
use windows_sys::Win32::Foundation::POINT;

impl Host {
    pub(in crate::host) fn pane_at_pointer(
        &self,
        point: POINT,
    ) -> Option<(PanePlacement, (u16, i32))> {
        let (pane, col, y) = self.pane_at_pixel(point)?;
        let row = shifted_row(y, self.renderer.cell_size().1, self.scroll_pixels(pane.id));
        Some((pane, (col, row)))
    }

    pub(in crate::host) fn pane_grid(&self, id: PaneId, pane: PaneRect) -> GridPlacement {
        let body = self.renderer.grid_placement();
        if let Some(pixels) = self
            .presented_split
            .as_ref()
            .and_then(|split| split.pane(id))
        {
            GridPlacement {
                origin: pixels.origin,
                ..body
            }
        } else {
            body.at_cell((pane.x, pane.y), self.renderer.cell_size())
        }
    }

    pub(super) fn body_cell(&self, point: POINT) -> (i64, i64) {
        let (cw, ch) = self.renderer.cell_size();
        let (x, y) = self
            .renderer
            .grid_placement()
            .local_pixel((point.x, point.y));
        (x.div_euclid(i64::from(cw)), y.div_euclid(i64::from(ch)))
    }

    pub(super) fn body_cell_at(&self, point: POINT) -> Option<(u16, u16)> {
        let (col, row) = self.body_cell(point);
        Some((col.try_into().ok()?, row.try_into().ok()?))
    }

    pub(in crate::host) fn pane_at_pixel(&self, point: POINT) -> Option<(PanePlacement, u16, i64)> {
        if self.chrome.covers(point) {
            return None;
        }
        self.session.visible().into_iter().find_map(|pane| {
            let (col, y) = self.pane_pixel_at(pane, point)?;
            Some((pane, col, y))
        })
    }

    fn pane_pixel_at(&self, pane: PanePlacement, point: POINT) -> Option<(u16, i64)> {
        let cell = self.renderer.cell_size();
        let body = self.body_grid((self.size.0, self.size.1));
        let pixels = PanePixels::live_terminal(self.presented_split.as_ref(), pane, body, cell)?;
        let point = (point.x, point.y);
        if !pixels.contains(point) {
            return None;
        }
        let grid = GridPlacement {
            origin: pixels.origin,
            ..body
        };
        let (x, y) = grid.local_pixel(point);
        let col = u16::try_from(x / i64::from(cell.0)).ok()?;
        Some((col, y))
    }

    pub(super) fn active_pane_cell_at(&self, rect: PaneRect, point: POINT) -> Option<(u16, i32)> {
        if self.chrome.covers(point) {
            return None;
        }
        let pane = PanePlacement {
            id: self.session.active_id(),
            rect,
        };
        let (col, y) = self.pane_pixel_at(pane, point)?;
        let row = shifted_row(y, self.renderer.cell_size().1, self.scroll_pixels(pane.id));
        Some((col, row))
    }

    pub(in crate::host) fn scroll_pixels(&self, pane: PaneId) -> u32 {
        if !self.scroll_phase_enabled(pane) {
            return 0;
        }
        let fraction = self
            .session
            .session(pane)
            .map_or(0., |session| session.scroll_fraction());
        fraction_pixels(fraction, self.renderer.cell_size().1)
    }

    pub(in crate::host) fn scroll_phase_enabled(&self, pane: PaneId) -> bool {
        self.config_error.is_none()
            && self.webviews.error().is_none()
            && (pane != self.session.active_id()
                || (!self.overlay.blocks_scroll_phase() && !self.keyboard.composing))
    }

    pub(super) fn mouse_position(
        &self,
        point: POINT,
        id: PaneId,
        pane: PaneRect,
    ) -> (u16, MousePixels) {
        let point = self.pane_grid(id, pane).local_pixel((point.x, point.y));
        let pixels = mouse_pixels(point, self.renderer.cell_size());
        let row = (pixels.y / pixels.cell_height).min(u32::from(pane.h.saturating_sub(1)));
        (row as u16, pixels)
    }

    pub(super) fn split_at_pointer(&self, point: POINT) -> Option<SplitDrag> {
        if self.chrome.covers(point)
            || self
                .presented_split
                .as_ref()
                .is_some_and(|frame| frame.contains((point.x, point.y)))
        {
            return None;
        }
        let cell = self.body_cell_at(point)?;
        dividers::split_at_cell(&self.session.visible(), self.grid_cells, cell)
    }

    pub(super) fn move_split(&mut self, point: POINT, split: SplitDrag) -> Result<()> {
        let Some(pane) = self
            .session
            .visible()
            .into_iter()
            .find(|pane| pane.id == split.pane)
        else {
            self.pointer.finish_split_drag();
            return Ok(());
        };
        let delta = dividers::split_delta(split, pane.rect, self.body_cell(point));
        let mut changed = self.session.adjust(split.pane, split.direction, delta);
        if !changed && delta != 0 {
            for _ in 0..delta
                .unsigned_abs()
                .min(u32::from(self.grid_cells.0.max(self.grid_cells.1)))
            {
                if !self
                    .session
                    .adjust(split.pane, split.direction, delta.signum())
                {
                    break;
                }
                changed = true;
            }
        }
        if changed {
            self.relayout_sessions()?;
        }
        Ok(())
    }

    pub(in crate::host) fn refresh_hover_position(&mut self) {
        let hover = self
            .pointer
            .inside_position()
            .and_then(|point| self.pane_at_pointer(point));
        self.pointer
            .set_hover(hover.map(|(pane, _)| pane.id), hover.map(|(_, cell)| cell));
    }

    pub(in crate::host) fn pointer_cell(&self, pt: POINT) -> (u16, i32, bool) {
        let (cw, ch) = self.renderer.cell_size();
        let pane = self.pane_grid(self.session.active_id(), self.session.active_rect());
        let (x, y) = pane.local_pixel((pt.x, pt.y));
        let clamped_x = x.max(0) as u32;
        let right = x >= 0
            && (clamped_x >= cw * u32::from(self.cells.0) || clamped_x % cw >= cw.div_ceil(2));
        let y = y.clamp(0, i64::from(self.cells.1) * i64::from(ch) - 1);
        let row = shifted_row(y, ch, self.scroll_pixels(self.session.active_id()));
        (
            (clamped_x / cw).min(u32::from(self.cells.0 - 1)) as u16,
            row,
            right,
        )
    }

    pub(in crate::host) fn extend_drag(&self) {
        let (col, row, right) = self.pointer_cell(self.pointer.drag_point());
        self.session.selection_extend_at(col, row, right);
    }

    pub(in crate::host) fn set_drag_scroll(&mut self, amount: i32) {
        match self.pointer.set_drag_scroll(amount) {
            DragScrollTransition::Unchanged | DragScrollTransition::Updated => {}
            DragScrollTransition::Stopped => self.timers.clear_drag(),
            DragScrollTransition::Started => self.timers.arm_drag(Instant::now()),
        }
    }
}
