use super::{Host, pointer::history_wheel_allowed};
use crate::wheel_curve::WheelCurve;
use laztty_session::PaneId;
use std::time::Instant;

pub(super) struct WheelAnimation {
    pane: PaneId,
    curve: WheelCurve,
}

impl Host {
    pub(super) fn schedule_wheel(&mut self, pane: PaneId, rows: f64) {
        let previous = self
            .wheel_animation
            .take()
            .filter(|motion| motion.pane == pane)
            .map(|motion| motion.curve);
        let Some(session) = self.session.session(pane) else {
            return;
        };
        let distance =
            session.clamp_scroll_delta(WheelCurve::requested_distance(rows, previous.as_ref()));
        if distance != 0. {
            let curve = WheelCurve::new(distance, previous.as_ref());
            self.wheel_animation = Some(WheelAnimation { pane, curve });
            if curve.deadline.is_none() {
                self.invalidate();
            }
        }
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
                && history_wheel_allowed(session.modes(), self.modifiers, false)
        });
        let Some(session) = session else {
            return false;
        };
        let bounded = session.clamp_scroll_delta(rows);
        if session.scroll_precise_for_frame(bounded) {
            self.scroll_pending = true;
            self.pressed_link = None;
        }
        bounded == rows
    }

    pub(super) fn finish_wheel_frame(&mut self, presented: bool, now: Instant) {
        let interval = self.frame_interval();
        if let Some(motion) = &mut self.wheel_animation
            && motion.curve.deadline.is_none()
            && !(presented && motion.curve.presented(now, interval))
        {
            self.wheel_animation = None;
        }
    }
}
