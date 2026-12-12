use super::Host;
use crate::wheel_curve::{WheelCurve, history_wheel_allowed, retarget_wheel_curve, wheel_ticks};
use laztty_core::{Cursor, Modes};
use laztty_session::PaneId;
use std::{
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

pub(super) struct WheelAnimation {
    pane: PaneId,
    curve: WheelCurve,
    copy_edge: Option<Cursor>,
}

#[derive(Debug, PartialEq, Eq)]
enum WheelFrameOutcome {
    Idle,
    Schedule(Option<Instant>),
    Settle,
    Clear,
}

/// Wheel tick accumulation, smooth-scroll animation, and pending scroll-step
/// tracking owned by `Host`.
#[derive(Default)]
pub(super) struct WheelState {
    remainder: f64,
    animation: Option<WheelAnimation>,
    step: Option<Receiver<()>>,
    scroll_pending: bool,
}

impl WheelState {
    pub(super) fn reset_remainder(&mut self) {
        self.remainder = 0.;
    }

    pub(super) fn accumulate_ticks(&mut self, rows: f64) -> i32 {
        wheel_ticks(&mut self.remainder, rows)
    }

    pub(super) fn clear_animation(&mut self) {
        self.animation = None;
    }

    pub(super) fn take_animation(&mut self) -> Option<WheelAnimation> {
        self.animation.take()
    }

    pub(super) fn take_animation_for(&mut self, pane: PaneId) -> Option<WheelAnimation> {
        self.animation.take().filter(|motion| motion.pane == pane)
    }

    pub(super) fn set_animation(&mut self, animation: WheelAnimation) {
        self.animation = Some(animation);
    }

    pub(super) fn moves_pane(&self, pane: PaneId) -> bool {
        self.animation
            .as_ref()
            .is_some_and(|motion| motion.pane == pane)
    }

    pub(super) fn copy_scroll_edge(&self, pane: PaneId) -> Option<Cursor> {
        self.animation
            .as_ref()
            .filter(|motion| motion.pane == pane)?
            .copy_edge
    }

    pub(super) fn has_copy_edge(&self) -> bool {
        self.animation
            .as_ref()
            .is_some_and(|motion| motion.copy_edge.is_some())
    }

    pub(super) fn clear_animation_deadline(&mut self) {
        if let Some(motion) = &mut self.animation {
            motion.curve.deadline = None;
        }
    }

    /// Returns `true` when an async history scroll step is still in flight or
    /// just completed (signaling the caller to wait for the paint before
    /// sampling the curve again).
    pub(super) fn poll_step(&mut self) -> bool {
        let Some(step) = &self.step else {
            return false;
        };
        if step.try_recv() != Err(TryRecvError::Empty) {
            self.step = None;
        }
        true
    }

    pub(super) fn record_step(&mut self, step: Receiver<()>) {
        self.step = Some(step);
        self.scroll_pending = true;
    }

    pub(super) fn mark_scroll_pending(&mut self) {
        self.scroll_pending = true;
    }

    pub(super) fn is_scroll_pending(&self) -> bool {
        self.scroll_pending
    }

    pub(super) fn on_presented(&mut self) {
        self.scroll_pending = self.step.is_some();
    }

    fn step_ready_animation(&mut self, now: Instant, interval: Duration) -> Option<(PaneId, f64)> {
        let motion = self
            .animation
            .as_mut()
            .filter(|motion| motion.curve.deadline.is_none())?;
        let pane = motion.pane;
        let rows = motion.curve.step(now, interval);
        Some((pane, rows))
    }

    fn finish_frame(
        &mut self,
        presented: bool,
        now: Instant,
        interval: Duration,
    ) -> WheelFrameOutcome {
        if self.step.is_some() {
            return WheelFrameOutcome::Idle;
        }
        let Some(motion) = &mut self.animation else {
            return WheelFrameOutcome::Idle;
        };
        if motion.curve.deadline.is_some() {
            return WheelFrameOutcome::Idle;
        }
        if presented && motion.curve.presented(now, interval) {
            WheelFrameOutcome::Schedule(motion.curve.deadline)
        } else if !presented && motion.copy_edge.is_some() {
            WheelFrameOutcome::Settle
        } else {
            WheelFrameOutcome::Clear
        }
    }
}

impl Host {
    pub(super) fn schedule_wheel(&mut self, pane: PaneId, rows: f64) {
        self.schedule_scroll(pane, rows, None);
    }

    pub(super) fn schedule_copy_scroll(&mut self, pane: PaneId, rows: f64, edge: Cursor) {
        self.schedule_scroll(pane, rows, Some(edge));
    }

    fn schedule_scroll(&mut self, pane: PaneId, rows: f64, copy_edge: Option<Cursor>) {
        let previous = self.wheel.take_animation_for(pane);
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
            self.wheel.set_animation(WheelAnimation {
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
        self.wheel.clear_animation();
        self.timers.clear_wheel();
    }

    pub(super) fn history_scroll_allowed(&self, pane: PaneId, modes: Modes) -> bool {
        (self.overlay.is_copy_mode() && pane == self.session.active_id())
            || history_wheel_allowed(modes, self.modifiers, self.pointer.is_dragging())
    }

    pub(super) fn wheel_moves_pane(&self, pane: PaneId) -> bool {
        self.wheel.moves_pane(pane)
    }

    pub(super) fn copy_scroll_edge(&self, pane: PaneId) -> Option<Cursor> {
        self.wheel.copy_scroll_edge(pane)
    }

    pub(super) fn wheel_due(&mut self, now: Instant) -> bool {
        if self.timers.take_wheel_due(now) {
            self.wheel.clear_animation_deadline();
            true
        } else {
            false
        }
    }

    pub(super) fn advance_wheel_frame(&mut self, now: Instant) {
        if self.wheel.poll_step() {
            // Paint the completed step before sampling the curve again.
            return;
        }
        let interval = self.frame_interval();
        let Some((pane, rows)) = self.wheel.step_ready_animation(now, interval) else {
            return;
        };
        if !self.apply_wheel_frame(pane, rows) {
            self.clear_wheel_animation();
        }
    }

    pub(super) fn cancel_wheel_animation(&mut self) {
        if self.wheel.has_copy_edge() {
            self.settle_wheel_animation();
        } else {
            self.clear_wheel_animation();
        }
    }

    pub(super) fn settle_wheel_animation(&mut self) {
        self.timers.clear_wheel();
        if let Some(motion) = self.wheel.take_animation() {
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
            let step = session.schedule_history_scroll(
                bounded,
                self.modifiers.shift,
                self.overlay.is_copy_mode() && pane == self.session.active_id(),
            );
            self.wheel.record_step(step);
            self.pointer.clear_pressed_link();
        }
        bounded == rows
    }

    pub(super) fn finish_wheel_frame(&mut self, presented: bool, now: Instant) {
        let interval = self.frame_interval();
        match self.wheel.finish_frame(presented, now, interval) {
            WheelFrameOutcome::Idle => (),
            WheelFrameOutcome::Schedule(deadline) => self.timers.set_wheel(deadline),
            WheelFrameOutcome::Settle => {
                self.settle_wheel_animation();
                self.invalidate();
            }
            WheelFrameOutcome::Clear => self.clear_wheel_animation(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_session::FIRST_PANE_ID;
    use std::sync::mpsc;

    fn sample_animation(pane: PaneId, copy_edge: Option<Cursor>) -> WheelAnimation {
        let curve = retarget_wheel_curve(None, 3.0, copy_edge.is_none(), |d| d)
            .expect("non-zero scroll creates curve");
        WheelAnimation {
            pane,
            curve,
            copy_edge,
        }
    }

    #[test]
    fn remainder_accumulates_ticks_and_resets() {
        let mut wheel = WheelState::default();
        assert_eq!(wheel.accumulate_ticks(0.4), 0);
        assert_eq!(wheel.accumulate_ticks(0.7), 1);
        wheel.reset_remainder();
        assert_eq!(wheel.accumulate_ticks(0.4), 0);
    }

    #[test]
    fn step_and_scroll_pending_lifecycle() {
        let mut wheel = WheelState::default();
        assert!(!wheel.is_scroll_pending());
        assert!(!wheel.poll_step());

        wheel.mark_scroll_pending();
        assert!(wheel.is_scroll_pending());
        wheel.on_presented();
        assert!(!wheel.is_scroll_pending());

        let (tx, rx) = mpsc::channel();
        wheel.record_step(rx);
        assert!(wheel.is_scroll_pending());
        // Still pending while the step receiver has not delivered.
        wheel.on_presented();
        assert!(wheel.is_scroll_pending());
        assert!(wheel.poll_step());
        assert!(wheel.is_scroll_pending());

        tx.send(()).unwrap();
        // Consumes the completed step and signals caller to paint first.
        assert!(wheel.poll_step());
        wheel.on_presented();
        assert!(!wheel.is_scroll_pending());
        assert!(!wheel.poll_step());
    }

    fn sample_cursor(row: u16, col: u16) -> Cursor {
        Cursor {
            row,
            col,
            shape: laztty_core::CursorShape::Block,
            blinking: false,
        }
    }

    #[test]
    fn animation_tracking_copy_edge_and_pane_filtering() {
        let mut wheel = WheelState::default();
        let edge = sample_cursor(2, 4);
        wheel.set_animation(sample_animation(FIRST_PANE_ID, Some(edge)));

        assert!(wheel.moves_pane(FIRST_PANE_ID));
        assert_eq!(
            wheel
                .copy_scroll_edge(FIRST_PANE_ID)
                .map(|c| (c.row, c.col)),
            Some((2, 4))
        );
        assert!(wheel.has_copy_edge());

        let other_pane = FIRST_PANE_ID + 1;
        assert!(!wheel.moves_pane(other_pane));
        assert!(wheel.copy_scroll_edge(other_pane).is_none());
        assert!(wheel.take_animation_for(other_pane).is_none());
        assert!(!wheel.moves_pane(FIRST_PANE_ID));
        assert!(!wheel.has_copy_edge());
    }

    #[test]
    fn finish_frame_handles_unpresented_copy_vs_normal_and_inflight_step() {
        let now = Instant::now();
        let interval = Duration::from_millis(16);

        let mut wheel = WheelState::default();
        wheel.set_animation(sample_animation(FIRST_PANE_ID, Some(sample_cursor(0, 0))));
        assert_eq!(
            wheel.finish_frame(false, now, interval),
            WheelFrameOutcome::Settle
        );

        let mut wheel = WheelState::default();
        wheel.set_animation(sample_animation(FIRST_PANE_ID, None));
        assert_eq!(
            wheel.finish_frame(false, now, interval),
            WheelFrameOutcome::Clear
        );

        let (_tx, rx) = mpsc::channel();
        wheel.record_step(rx);
        assert_eq!(
            wheel.finish_frame(false, now, interval),
            WheelFrameOutcome::Idle
        );
    }
}
