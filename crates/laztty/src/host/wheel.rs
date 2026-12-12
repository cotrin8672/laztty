use super::Host;
use crate::wheel_curve::{WheelCurve, history_wheel_allowed, retarget_wheel_curve};
use laztty_core::{Cursor, Modes};
use laztty_session::PaneId;
use std::{sync::mpsc::TryRecvError, time::Instant};

pub(super) struct WheelAnimation {
    pane: PaneId,
    curve: WheelCurve,
    copy_edge: Option<Cursor>,
}

impl Host {
    pub(super) fn schedule_wheel(&mut self, pane: PaneId, rows: f64) {
        self.schedule_scroll(pane, rows, None);
    }

    pub(super) fn schedule_copy_scroll(&mut self, pane: PaneId, rows: f64, edge: Cursor) {
        self.schedule_scroll(pane, rows, Some(edge));
    }

    fn schedule_scroll(&mut self, pane: PaneId, rows: f64, copy_edge: Option<Cursor>) {
        let previous = self
            .wheel_animation
            .take()
            .filter(|motion| motion.pane == pane);
        self.timers.clear_wheel();
        let curve = previous.as_ref().map(|motion| &motion.curve);
        let accumulate = copy_edge.is_none()
            && previous
                .as_ref()
                .is_none_or(|motion| motion.copy_edge.is_none());
        let Some(session) = self.session.session(pane) else {
            return;
        };
        if let Some(curve) = retarget_wheel_curve(curve, rows, accumulate, |candidate| {
            session.clamp_scroll_delta(candidate)
        }) {
            let deadline = curve.deadline;
            self.wheel_animation = Some(WheelAnimation {
                pane,
                curve,
                copy_edge,
            });
            self.timers.set_wheel(deadline);
            if deadline.is_none() {
                self.invalidate();
            }
        }
    }

    pub(super) fn clear_wheel_animation(&mut self) {
        self.wheel_animation = None;
        self.timers.clear_wheel();
    }

    pub(super) fn history_scroll_allowed(&self, pane: PaneId, modes: Modes) -> bool {
        (self.overlay.is_copy_mode() && pane == self.session.active_id())
            || history_wheel_allowed(modes, self.modifiers, self.pointer.is_dragging())
    }

    pub(super) fn wheel_moves_pane(&self, pane: PaneId) -> bool {
        self.wheel_animation
            .as_ref()
            .is_some_and(|motion| motion.pane == pane)
    }

    pub(super) fn copy_scroll_edge(&self, pane: PaneId) -> Option<Cursor> {
        self.wheel_animation
            .as_ref()
            .filter(|motion| motion.pane == pane)?
            .copy_edge
    }

    pub(super) fn wheel_due(&mut self, now: Instant) -> bool {
        if self.timers.take_wheel_due(now) {
            if let Some(motion) = &mut self.wheel_animation {
                motion.curve.deadline = None;
            }
            true
        } else {
            false
        }
    }

    pub(super) fn advance_wheel_frame(&mut self, now: Instant) {
        if let Some(step) = &self.wheel_step {
            if step.try_recv() == Err(TryRecvError::Empty) {
                return;
            }
            self.wheel_step = None;
            // Paint the completed step before sampling the curve again.
            return;
        }
        let interval = self.frame_interval();
        let Some(motion) = self
            .wheel_animation
            .as_mut()
            .filter(|motion| motion.curve.deadline.is_none())
        else {
            return;
        };
        let pane = motion.pane;
        let rows = motion.curve.step(now, interval);
        if !self.apply_wheel_frame(pane, rows) {
            self.clear_wheel_animation();
        }
    }

    pub(super) fn cancel_wheel_animation(&mut self) {
        if self
            .wheel_animation
            .as_ref()
            .is_some_and(|motion| motion.copy_edge.is_some())
        {
            self.settle_wheel_animation();
        } else {
            self.clear_wheel_animation();
        }
    }

    pub(super) fn settle_wheel_animation(&mut self) {
        self.timers.clear_wheel();
        if let Some(motion) = self.wheel_animation.take() {
            self.apply_wheel_frame(motion.pane, motion.curve.remaining());
        }
    }

    fn apply_wheel_frame(&mut self, pane: PaneId, rows: f64) -> bool {
        let session = self.session.session(pane).filter(|session| {
            self.session.visible_rect(pane).is_some()
                && self.scroll_phase_enabled(pane)
                && !self.pointer.blocks_chrome()
                && self.history_scroll_allowed(pane, session.display_modes())
        });
        let Some(session) = session else {
            return false;
        };
        let bounded = session.clamp_scroll_delta(rows);

        if bounded != 0. {
            self.wheel_step = Some(session.schedule_history_scroll(
                bounded,
                self.modifiers.shift,
                self.overlay.is_copy_mode() && pane == self.session.active_id(),
            ));
            self.scroll_pending = true;
            self.pointer.clear_pressed_link();
        }
        bounded == rows
    }

    pub(super) fn finish_wheel_frame(&mut self, presented: bool, now: Instant) {
        if self.wheel_step.is_some() {
            return;
        }
        let interval = self.frame_interval();
        if let Some(motion) = &mut self.wheel_animation
            && motion.curve.deadline.is_none()
        {
            if presented && motion.curve.presented(now, interval) {
                self.timers.set_wheel(motion.curve.deadline);
            } else if !presented && motion.copy_edge.is_some() {
                self.settle_wheel_animation();
                self.invalidate();
            } else {
                self.clear_wheel_animation();
            }
        }
    }
}
