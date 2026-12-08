use super::{
    AttachedWindow,
    scene::{Pane, Scene},
};
use crate::{
    host::pointer::{WheelMode, wheel_mode},
    input_state::take_due,
    session_wire::{ScrollAck, WheelScroll},
    wheel_curve::WheelCurve,
};
use laztty_core::Modifiers;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Wheel {
    motion: Option<Motion>,
    serial: u64,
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

impl Pane {
    fn can_scroll_history(&self, mods: Modifiers) -> bool {
        !self.frame.modes.alternate_screen
            && wheel_mode(self.frame.modes, mods, false) == WheelMode::History
    }

    fn clamp_scroll(&self, rows: f64, pending: f64) -> f64 {
        let end = f64::from(self.history_rows);
        let current =
            (self.frame.scroll_offset as f64 + self.frame.scroll_fraction + pending).clamp(0., end);
        rows.clamp(-current, end - current)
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
        let distance = target.clamp_scroll(WheelCurve::requested_distance(rows, curve), unsampled);
        if distance != 0. {
            let curve = WheelCurve::new(distance, curve);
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
        let Some((motion, ack)) = self.wheel.motion.as_mut().zip(ack) else {
            return;
        };
        let Some(step) = motion
            .pending
            .as_ref()
            .filter(|step| step.serial == ack.serial)
        else {
            return;
        };
        if step.superseded {
            motion.pending = None;
            self.queue_wheel_step(now);
        } else if ack.moved && motion.curve.presented(now, self.frame_interval) {
            motion.pending = None;
        } else {
            self.cancel_wheel();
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
        self.wheel.serial = self.wheel.serial.wrapping_add(1);
        let serial = self.wheel.serial;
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
