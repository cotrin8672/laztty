use super::{Host, pointer::history_wheel_allowed};
use laztty_session::PaneId;
use std::time::{Duration, Instant};
use winit::event::MouseScrollDelta;

const DURATION: Duration = Duration::from_millis(120);

pub(super) fn is_notched(delta: MouseScrollDelta) -> bool {
    matches!(delta, MouseScrollDelta::LineDelta(_, y)
        if y.is_finite() && y != 0. && y == y.trunc())
}

pub(super) struct WheelAnimation {
    pane: PaneId,
    distance: f64,
    traveled: f64,
    started: Option<Instant>,
    deadline: Option<Instant>,
}

impl WheelAnimation {
    fn new(pane: PaneId, distance: f64) -> Self {
        Self {
            pane,
            distance,
            traveled: 0.,
            started: None,
            deadline: None,
        }
    }

    fn remaining_for(&self, pane: PaneId) -> f64 {
        if self.pane == pane {
            self.distance - self.traveled
        } else {
            0.
        }
    }

    fn step(&mut self, now: Instant, interval: Duration) -> f64 {
        // Present a bounded first step even if the event loop waited longer
        // than the whole animation before its first redraw.
        let lead = interval.min(DURATION / 4);
        let elapsed = self
            .started
            .map_or(Duration::ZERO, |time| now.saturating_duration_since(time));
        let progress =
            (lead.saturating_add(elapsed).as_secs_f64() / DURATION.as_secs_f64()).min(1.);
        let traveled = self.distance * (1. - (1. - progress).powi(3));
        let delta = traveled - self.traveled;
        self.traveled = traveled;
        delta
    }

    fn presented(&mut self, now: Instant, interval: Duration) -> bool {
        if self.traveled == self.distance {
            return false;
        }
        self.started.get_or_insert(now);
        self.deadline = Some(now + interval);
        true
    }
}

impl Host {
    pub(super) fn schedule_wheel(&mut self, pane: PaneId, rows: f64) {
        let remaining = self
            .wheel_animation
            .take()
            .map_or(0., |motion| motion.remaining_for(pane));
        let Some(session) = self.session.session(pane) else {
            return;
        };
        let distance = session.clamp_scroll_delta(remaining + rows);
        if distance != 0. {
            self.wheel_animation = Some(WheelAnimation::new(pane, distance));
            self.invalidate();
        }
    }

    pub(super) fn wheel_deadline(&self) -> Option<Instant> {
        self.wheel_animation.as_ref()?.deadline
    }

    pub(super) fn wheel_due(&mut self, now: Instant) -> bool {
        self.wheel_animation
            .as_mut()
            .is_some_and(|motion| crate::input_state::take_due(&mut motion.deadline, now))
    }

    pub(super) fn advance_wheel_frame(&mut self, now: Instant) {
        let Some(motion) = &self.wheel_animation else {
            return;
        };
        if motion.deadline.is_some() {
            return;
        }
        let pane = motion.pane;
        let session = self.session.session(pane).filter(|session| {
            self.session.visible_rect(pane).is_some()
                && self.scroll_phase_enabled(pane)
                && !self.dragging
                && self.app_button.is_none()
                && self.split_drag.is_none()
                && history_wheel_allowed(session.modes(), self.modifiers, false)
        });
        let Some(session) = session else {
            self.wheel_animation = None;
            return;
        };
        let interval = self.frame_interval();
        let rows = self.wheel_animation.as_mut().unwrap().step(now, interval);
        let bounded = session.clamp_scroll_delta(rows);
        if session.scroll_precise_for_frame(bounded) {
            self.scroll_pending = true;
            self.pressed_link = None;
        }
        if bounded != rows {
            self.wheel_animation = None;
        }
    }

    pub(super) fn finish_wheel_frame(&mut self, presented: bool, now: Instant) {
        let interval = self.frame_interval();
        if let Some(motion) = &mut self.wheel_animation
            && motion.deadline.is_none()
            && !(presented && motion.presented(now, interval))
        {
            self.wheel_animation = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    const INTERVAL: Duration = Duration::from_millis(16);

    #[test]
    fn integral_vertical_line_delta_is_the_only_animated_input() {
        assert!(is_notched(MouseScrollDelta::LineDelta(0., 1.)));
        assert!(is_notched(MouseScrollDelta::LineDelta(0., -2.)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(0., 0.5)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(1., 0.)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(0., f32::INFINITY)));
        assert!(!is_notched(MouseScrollDelta::PixelDelta(
            PhysicalPosition::new(0., 3.)
        )));
    }

    #[test]
    fn delayed_first_redraw_still_begins_with_one_intermediate_step() {
        let delayed = Instant::now() + Duration::from_secs(5);
        let mut motion = WheelAnimation::new(2, 3.);
        let mut moved = motion.step(delayed, INTERVAL);
        assert!(moved > 0. && moved < 3.);
        let ready = delayed + Duration::from_secs(5);
        assert_eq!(motion.step(ready, INTERVAL), 0.);
        assert!(motion.presented(ready, INTERVAL));
        let mut frames = 1;
        while let Some(deadline) = motion.deadline.take() {
            moved += motion.step(deadline, INTERVAL);
            frames += 1;
            if !motion.presented(deadline, INTERVAL) {
                break;
            }
            assert!(frames < 12);
        }
        assert!((moved - 3.).abs() < 1e-12);
        assert!(frames > 2);
        assert!(motion.deadline.is_none());
    }

    #[test]
    fn repeated_and_opposite_notches_retarget_from_the_drawn_phase() {
        let now = Instant::now();
        let mut motion = WheelAnimation::new(4, 3.);
        let first = motion.step(now, INTERVAL);
        let remaining = motion.remaining_for(4);
        assert!((first + remaining + 3. - 6.).abs() < 1e-12);
        assert!((first + remaining - 3.).abs() < 1e-12);
        assert_eq!(motion.remaining_for(5), 0.);
    }
}
