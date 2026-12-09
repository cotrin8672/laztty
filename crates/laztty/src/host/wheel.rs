use super::{Host, pointer::history_wheel_allowed};
use crate::wheel_curve::WheelCurve;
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
        let curve = previous.as_ref().map(|motion| &motion.curve);
        let rows = if copy_edge.is_none()
            && previous
                .as_ref()
                .is_none_or(|motion| motion.copy_edge.is_none())
        {
            WheelCurve::requested_distance(rows, curve)
        } else {
            rows
        };
        let Some(session) = self.session.session(pane) else {
            return;
        };
        let distance = session.clamp_scroll_delta(rows);
        if distance != 0. {
            let curve = WheelCurve::new(distance, curve);
            self.wheel_animation = Some(WheelAnimation {
                pane,
                curve,
                copy_edge,
            });
            if curve.deadline.is_none() {
                self.invalidate();
            }
        }
    }

    pub(super) fn history_scroll_allowed(&self, pane: PaneId, modes: Modes) -> bool {
        (self.copy_mode && pane == self.session.active_id())
            || history_wheel_allowed(modes, self.modifiers, self.dragging)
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

    pub(super) fn wheel_deadline(&self) -> Option<Instant> {
        self.wheel_animation.as_ref()?.curve.deadline
    }

    pub(super) fn wheel_due(&mut self, now: Instant) -> bool {
        self.wheel_animation
            .as_mut()
            .is_some_and(|motion| crate::input_state::take_due(&mut motion.curve.deadline, now))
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
            self.wheel_animation = None;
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
            self.wheel_animation = None;
        }
    }

    pub(super) fn settle_wheel_animation(&mut self) {
        if let Some(motion) = self.wheel_animation.take() {
            self.apply_wheel_frame(motion.pane, motion.curve.remaining());
        }
    }

    fn apply_wheel_frame(&mut self, pane: PaneId, rows: f64) -> bool {
        let session = self.session.session(pane).filter(|session| {
            self.session.visible_rect(pane).is_some()
                && self.scroll_phase_enabled(pane)
                && !self.dragging
                && self.app_button.is_none()
                && self.split_drag.is_none()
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
                self.copy_mode && pane == self.session.active_id(),
            ));
            self.scroll_pending = true;
            self.pressed_link = None;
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
            && !(presented && motion.curve.presented(now, interval))
        {
            if !presented && motion.copy_edge.is_some() {
                self.settle_wheel_animation();
                self.invalidate();
            } else {
                self.wheel_animation = None;
            }
        }
    }
}
