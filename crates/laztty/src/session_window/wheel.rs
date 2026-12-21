use super::{
    AttachedWindow,
    scene::{Pane, Scene},
};
use crate::{
    input_state::take_due,
    session_wire::{ScrollAck, WheelScroll},
    wheel_curve::history_wheel_allowed,
};
use laztty_geometry::wheel_curve::{WheelCurve, clamp_scroll_delta, retarget_wheel_curve};
use laztty_terminal_api::Modifiers;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Wheel {
    motion: Option<Motion>,
    serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentedOutcome {
    Ignore,
    Advance,
    QueueNext,
    Cancel,
}

struct Motion {
    pane: u64,
    curve: WheelCurve,
    pending: Option<Step>,
}

struct Step {
    serial: u64,
    rows: f64,
    superseded: bool,
}

impl Wheel {
    fn presented(
        &mut self,
        ack: Option<ScrollAck>,
        now: Instant,
        interval: Duration,
    ) -> PresentedOutcome {
        let Some((motion, ack)) = self.motion.as_mut().zip(ack) else {
            return PresentedOutcome::Ignore;
        };
        let Some(step) = motion
            .pending
            .as_ref()
            .filter(|step| step.serial == ack.serial)
        else {
            return PresentedOutcome::Ignore;
        };
        if step.superseded {
            motion.pending = None;
            PresentedOutcome::QueueNext
        } else if ack.moved && motion.curve.presented(now, interval) {
            motion.pending = None;
            PresentedOutcome::Advance
        } else {
            self.motion = None;
            PresentedOutcome::Cancel
        }
    }

    fn next_serial(&mut self) -> u64 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }
}

impl Pane {
    fn can_scroll_history(&self, mods: Modifiers) -> bool {
        history_wheel_allowed(self.frame.modes, mods, false)
    }

    fn clamp_scroll(&self, rows: f64, pending: f64) -> f64 {
        clamp_scroll_delta(
            self.frame.scroll_offset,
            self.frame.scroll_fraction,
            pending,
            self.history_rows,
            rows,
        )
    }
}

impl AttachedWindow {
    pub(super) fn scroll_history(&mut self, pane: u64, rows: f64, notched: bool) {
        if !rows.is_finite() || rows == 0. {
            return;
        }
        if !notched || !self.animations_enabled || self.split_transition.is_some() {
            self.cancel_wheel();
            self.send_wheel(pane, rows, None);
            return;
        }
        let previous = self
            .wheel
            .motion
            .take()
            .filter(|motion| motion.pane == pane);
        let Some(scene) = self.scene.as_ref() else {
            return;
        };
        let Some(target) = scene.pane(pane) else {
            return;
        };
        let curve = previous.as_ref().map(|motion| &motion.curve);
        let unsampled = previous
            .as_ref()
            .and_then(|motion| motion.pending.as_ref())
            .filter(|step| scene.scroll_ack.is_none_or(|ack| ack.serial != step.serial))
            .map_or(0., |step| step.rows);
        if let Some(curve) = retarget_wheel_curve(curve, rows, true, |candidate| {
            target.clamp_scroll(candidate, unsampled)
        }) {
            let pending = previous.and_then(|motion| {
                motion.pending.map(|step| Step {
                    superseded: true,
                    ..step
                })
            });
            self.wheel.motion = Some(Motion {
                pane,
                curve,
                pending,
            });
            self.queue_wheel_step(Instant::now());
        }
    }

    pub(super) fn cancel_wheel(&mut self) {
        self.wheel.motion = None;
    }

    pub(super) fn settle_wheel(&mut self) {
        if let Some(motion) = self.wheel.motion.take() {
            self.send_wheel(motion.pane, motion.curve.remaining(), None);
        }
    }

    pub(super) fn wheel_scene_changed(&mut self, next: &Scene) {
        if self.wheel.motion.as_ref().is_some_and(|motion| {
            self.scene.as_ref().is_some_and(|old| {
                old.tab != next.tab || old.layout_revision != next.layout_revision
            }) || next
                .pane(motion.pane)
                .is_none_or(|pane| !pane.can_scroll_history(self.keys.mods))
        }) {
            self.cancel_wheel();
        }
    }

    pub(super) fn wheel_timer(&mut self, now: Instant) -> Option<Instant> {
        if self
            .wheel
            .motion
            .as_mut()
            .is_some_and(|motion| take_due(&mut motion.curve.deadline, now))
        {
            self.queue_wheel_step(now);
        }
        self.wheel.motion.as_ref()?.curve.deadline
    }

    pub(super) fn wheel_presented(&mut self, ack: Option<ScrollAck>, now: Instant) {
        if self.wheel.presented(ack, now, self.frame_interval) == PresentedOutcome::QueueNext {
            self.queue_wheel_step(now);
        }
    }

    fn queue_wheel_step(&mut self, now: Instant) {
        let Some(mut motion) = self.wheel.motion.take() else {
            return;
        };
        if motion.pending.is_some() || motion.curve.deadline.is_some() {
            self.wheel.motion = Some(motion);
            return;
        }
        let Some(pane) = self
            .scene
            .as_ref()
            .and_then(|scene| scene.pane(motion.pane))
        else {
            return;
        };
        if !pane.can_scroll_history(self.keys.mods) {
            return;
        }
        let delta = motion.curve.step(now, self.frame_interval);
        let rows = pane.clamp_scroll(delta, 0.);
        if rows == 0. {
            if delta == 0. && motion.curve.presented(now, self.frame_interval) {
                self.wheel.motion = Some(motion);
            }
            return;
        }
        let serial = self.wheel.next_serial();
        if self.send_wheel(motion.pane, rows, Some(serial)) {
            motion.pending = Some(Step {
                serial,
                rows,
                superseded: false,
            });
            self.wheel.motion = Some(motion);
        }
    }

    fn send_wheel(&mut self, pane: u64, rows: f64, serial: Option<u64>) -> bool {
        if rows == 0. || !self.layout_displayed() {
            return false;
        }
        match self.client.scroll(WheelScroll {
            pane,
            rows,
            shift: self.keys.mods.shift,
            serial,
        }) {
            Ok(()) => true,
            Err(error) => {
                self.show_notice(error.to_string());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_presented_tracks_matching_serial_superseded_and_stalled_acks() {
        let interval = Duration::from_millis(16);
        let start = Instant::now();
        let mut curve = WheelCurve::new(3.0, None);
        let _ = curve.step(start, interval);
        let mut wheel = Wheel {
            motion: Some(Motion {
                pane: 1,
                curve,
                pending: Some(Step {
                    serial: 7,
                    rows: 0.5,
                    superseded: false,
                }),
            }),
            serial: 7,
        };

        assert_eq!(
            wheel.presented(None, start, interval),
            PresentedOutcome::Ignore
        );
        assert_eq!(
            wheel.presented(
                Some(ScrollAck {
                    serial: 6,
                    moved: true,
                }),
                start,
                interval,
            ),
            PresentedOutcome::Ignore
        );
        assert_eq!(
            wheel.presented(
                Some(ScrollAck {
                    serial: 7,
                    moved: true,
                }),
                start + interval,
                interval,
            ),
            PresentedOutcome::Advance
        );
        // With motion present but pending == None, presented is ignored.
        assert_eq!(
            wheel.presented(
                Some(ScrollAck {
                    serial: 7,
                    moved: true,
                }),
                start + interval,
                interval,
            ),
            PresentedOutcome::Ignore
        );

        let motion = wheel.motion.as_mut().unwrap();
        motion.pending = Some(Step {
            serial: 8,
            rows: 0.5,
            superseded: true,
        });
        assert_eq!(
            wheel.presented(
                Some(ScrollAck {
                    serial: 8,
                    moved: true,
                }),
                start + interval * 2,
                interval,
            ),
            PresentedOutcome::QueueNext
        );

        let motion = wheel.motion.as_mut().unwrap();
        motion.pending = Some(Step {
            serial: 9,
            rows: 0.5,
            superseded: false,
        });
        assert_eq!(
            wheel.presented(
                Some(ScrollAck {
                    serial: 9,
                    moved: false,
                }),
                start + interval * 3,
                interval,
            ),
            PresentedOutcome::Cancel
        );
        assert!(wheel.motion.is_none());

        // Final curve frame (`moved: true` when `curve.presented` returns false) settles & clears motion.
        let mut settling_curve = WheelCurve::new(1.0, None);
        let _ = settling_curve.step(start, interval);
        assert!(settling_curve.presented(start, interval));
        let settled_time = start + Duration::from_secs(2);
        let _ = settling_curve.step(settled_time, interval);
        let mut final_wheel = Wheel {
            motion: Some(Motion {
                pane: 1,
                curve: settling_curve,
                pending: Some(Step {
                    serial: 10,
                    rows: 1.0,
                    superseded: false,
                }),
            }),
            serial: 10,
        };
        assert_eq!(
            final_wheel.presented(
                Some(ScrollAck {
                    serial: 10,
                    moved: true,
                }),
                settled_time,
                interval,
            ),
            PresentedOutcome::Cancel
        );
        assert!(final_wheel.motion.is_none());
    }
}
