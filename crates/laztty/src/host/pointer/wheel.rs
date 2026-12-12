use crate::host::Host;
use crate::wheel_curve::{WheelStep, classify_wheel_step, wheel_mode, wheel_rows};
use anyhow::Result;
use laztty_core::{Modifiers, MousePixels};
use laztty_session::PaneId;
use windows_sys::Win32::Foundation::POINT;
use winit::event::MouseScrollDelta;

impl Host {
    pub(super) fn scroll_history_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
        hovered: Option<PaneId>,
        notched: bool,
    ) -> bool {
        if self.pointer.split_drag().is_some() {
            return false;
        }
        let active = self.session.active_id();
        let target = if self.pointer.has_terminal_gesture() {
            Some(active)
        } else if self.chrome.tab_at(point).is_some() {
            None
        } else {
            hovered
        };
        let Some(pane) = target else { return false };
        if !self.scroll_phase_enabled(pane) {
            return false;
        }
        let Some(session) = self.session.session(pane) else {
            return false;
        };
        if !self.history_scroll_allowed(pane, session.modes()) {
            return false;
        }

        let rows = wheel_rows(delta, self.renderer.cell_size().1, true);
        self.wheel.reset_remainder();
        if rows == 0. {
            return true;
        }
        if notched && self.animations_enabled && !self.pointer.has_terminal_gesture() {
            self.pointer.clear_pressed_link();
            self.schedule_wheel(pane, rows);
            return true;
        }
        self.wheel.clear_animation();
        self.timers.clear_wheel();
        if session.scroll_precise(rows) {
            self.wheel.mark_scroll_pending();
            self.pointer.clear_pressed_link();
            self.refresh_hover_position();
            if self.pointer.is_dragging() {
                self.pointer.set_drag_point(point);
                self.extend_drag();
            }
            self.invalidate();
        }
        true
    }

    pub(super) fn terminal_wheel(
        &mut self,
        pane: PaneId,
        point: POINT,
        (col, row, pixels): (u16, u16, MousePixels),
        ticks: i32,
    ) -> Result<()> {
        let mods = self.modifiers;
        let Some(session) = self.session.session(pane) else {
            return Ok(());
        };
        match classify_wheel_step(
            wheel_mode(session.modes(), mods, self.pointer.is_dragging()),
            ticks,
            None,
        ) {
            Some(WheelStep::Zoom(steps)) => return self.zoom_by(Some(steps)),
            Some(WheelStep::Mouse { event, count }) => {
                for _ in 0..count {
                    session.mouse_at(event, col, row, mods, pixels)?;
                }
            }
            Some(WheelStep::Alternate { key, count }) => {
                for _ in 0..count {
                    session.key(key, Modifiers::default())?;
                }
            }
            Some(WheelStep::HistoryTicks(steps)) => {
                session.scroll(steps * 3);
                if self.pointer.is_dragging() {
                    self.pointer.set_drag_point(point);
                    self.extend_drag();
                }
            }
            None => (),
        }
        if pane != self.session.active_id() {
            self.invalidate();
        }
        Ok(())
    }
}
