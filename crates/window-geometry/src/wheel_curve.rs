//! Frame-rate independent gliding of discrete wheel notches.
//!
//! A critically damped spring pulls the presented position toward the
//! wheel's target. Each notch only moves the target, so the speed stays
//! continuous while notches keep coming: a wheel turned at a steady rate
//! scrolls at a steady speed instead of stopping between notches, as easing
//! each notch to rest within a fixed duration does. The approach follows
//! Tern's `WheelScroll` (stencil-hq/tern, MIT, `lib/ui/src/wheel_scroll.rs`);
//! this is an independent implementation in rows rather than pixels.

use std::time::{Duration, Instant};

/// The spring's time constant (ms): its natural frequency is `1 / TAU_MS`.
pub(crate) const TAU_MS: f64 = 25.;
/// Share of the exponential closing speed (`gap / TAU_MS`) that a glide from
/// rest starts at. From 0.5 up the speed only falls after the first frame.
const LAUNCH: f64 = 0.5;
/// Travel (rows) left at which a glide lands on its target: under half a
/// physical pixel for cells up to 50 px tall.
const DONE_ROWS: f64 = 0.01;

#[derive(Clone, Copy, Debug)]
pub struct WheelCurve {
    /// Rows from the last sampled position to the target.
    left: f64,
    /// Rows per millisecond toward the target at `sampled_at`.
    speed: f64,
    sampled_at: Option<Instant>,
    /// The first sample was presented and fixed the time base.
    started: bool,
    pub deadline: Option<Instant>,
}

/// The speed a glide toward `distance` starts at. A same-direction glide under
/// way keeps its `carried` speed, capped at the exponential closing speed so a
/// target shortened by the history's end is approached without overshoot.
/// Otherwise the glide launches at [`LAUNCH`] of the closing speed.
pub(crate) fn launch_speed(distance: f64, carried: Option<f64>) -> f64 {
    let closing = distance / TAU_MS;
    match carried {
        Some(speed) if speed * distance > 0. => {
            if speed.abs() > closing.abs() {
                closing
            } else {
                speed
            }
        }
        _ => LAUNCH * closing,
    }
}

impl WheelCurve {
    pub fn requested_distance(rows: f64, previous: Option<&Self>) -> f64 {
        previous
            .filter(|old| old.left * rows > 0.)
            .map_or(rows, |old| rows + old.remaining())
    }

    /// Start from the presented position. The caller bounds the signed distance
    /// to the available history before constructing the curve.
    pub fn new(distance: f64, previous: Option<&Self>) -> Self {
        if !distance.is_finite() || distance == 0. {
            return Self {
                left: 0.,
                speed: 0.,
                sampled_at: None,
                started: false,
                deadline: None,
            };
        }
        // Join a same-direction glide that has already been sampled: keep its
        // time base, speed and next frame. Anything else (rest, a reversal, or
        // notches that arrive before the first frame) launches afresh.
        match previous.filter(|old| old.left * distance > 0. && old.sampled_at.is_some()) {
            Some(old) => Self {
                left: distance,
                speed: launch_speed(distance, Some(old.speed)),
                sampled_at: old.sampled_at,
                started: old.started,
                deadline: old.deadline,
            },
            None => Self {
                left: distance,
                speed: launch_speed(distance, None),
                sampled_at: None,
                started: false,
                deadline: None,
            },
        }
    }

    pub fn remaining(&self) -> f64 {
        self.left
    }

    /// Whether another frame is needed.
    pub fn active(&self) -> bool {
        self.left != 0.
    }

    /// Advance to `now` and return the travel since the previous sample.
    /// The spring is solved exactly over the elapsed time, so the position at
    /// a given time does not depend on how often it is sampled.
    pub fn step(&mut self, now: Instant, interval: Duration) -> f64 {
        if !self.active() {
            return 0.;
        }
        // Even a delayed initial redraw begins with an intermediate frame.
        let elapsed = self
            .sampled_at
            .map_or(interval, |at| now.saturating_duration_since(at));
        self.sampled_at = Some(now);
        let t = elapsed.as_secs_f64() * 1000.;
        if t <= 0. {
            return 0.;
        }
        // Critically damped: gap(t) = (g0 - c t) e^(-t/tau) with c = v0 - g0/tau,
        // speed(t) = (v0 - c t / tau) e^(-t/tau).
        let decay = (-t / TAU_MS).exp();
        let c = self.speed - self.left / TAU_MS;
        let gap = c.mul_add(-t, self.left) * decay;
        // `launch_speed` keeps the speed at or below the closing speed, so c
        // never pulls the gap past zero: the glide approaches without overshoot
        // and lands once the remainder is below a pixel.
        if !gap.is_finite() || gap.abs() < DONE_ROWS {
            let rest = self.left;
            self.left = 0.;
            self.speed = 0.;
            return rest;
        }
        self.speed = (c * t).mul_add(-1. / TAU_MS, self.speed) * decay;
        let travel = self.left - gap;
        self.left = gap;
        travel
    }

    pub fn presented(&mut self, now: Instant, interval: Duration) -> bool {
        if !self.active() {
            self.deadline = None;
            return false;
        }
        // Drawing (or fetching an attached frame) already consumed part of
        // this refresh period. Only wait for the part that remains.
        let sample = self.sampled_at.unwrap_or(now);
        if !std::mem::replace(&mut self.started, true)
            && now.saturating_duration_since(sample) > interval
        {
            // A first frame presented late does not spend the stall as motion.
            self.sampled_at = Some(now);
        }
        self.deadline = Some((sample + interval).max(now));
        true
    }
}

/// Clamp a relative step to the available history including unacknowledged travel.
pub fn clamp_scroll_delta(
    offset: usize,
    fraction: f64,
    pending: f64,
    history_rows: u32,
    rows: f64,
) -> f64 {
    if !rows.is_finite() {
        return 0.;
    }
    let end = f64::from(history_rows);
    let current = (offset as f64 + fraction + pending).clamp(0., end);
    rows.clamp(-current, end - current)
}

/// Start a replacement curve bounded by the current viewport.
pub fn retarget_wheel_curve(
    previous: Option<&WheelCurve>,
    rows: f64,
    accumulate: bool,
    clamp: impl FnOnce(f64) -> f64,
) -> Option<WheelCurve> {
    let rows = if accumulate {
        WheelCurve::requested_distance(rows, previous)
    } else {
        rows
    };
    let distance = clamp(rows);
    (distance.is_finite() && distance != 0.).then(|| WheelCurve::new(distance, previous))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(16);
    const CELL_PX: f64 = 22.;

    fn finish(curve: &mut WheelCurve, direction: f64) -> (f64, usize) {
        let mut total = 0.;
        let mut count = 0;
        while let Some(now) = curve.deadline.take() {
            let step = curve.step(now, INTERVAL);
            assert!(step * direction >= 0., "curve changed direction");
            total += step;
            count += 1;
            assert!(count < 20, "curve did not settle on time");
            curve.presented(now, INTERVAL);
        }
        (total, count)
    }

    #[test]
    fn each_notch_travels_three_rows_even_when_the_first_present_is_late() {
        let delayed = Instant::now() + Duration::from_secs(5);
        for direction in [1., -1.] {
            let mut curve = WheelCurve::new(3. * direction, None);
            let first = curve.step(delayed, INTERVAL);
            assert!(first * direction > 0. && first.abs() < 3.);
            let presented_at = delayed + Duration::from_secs(5);
            assert!(curve.presented(presented_at, INTERVAL));
            // The stall before the first present is not spent as motion.
            assert_eq!(curve.deadline, Some(presented_at));
            assert_eq!(curve.step(presented_at, INTERVAL), 0.);
            assert!(curve.presented(presented_at, INTERVAL));
            let (rest, frames) = finish(&mut curve, direction);
            assert!((first + rest - 3. * direction).abs() < 1e-12);
            assert!(frames > 1);
            assert_eq!(curve.remaining(), 0.);
        }
    }

    #[test]
    fn one_notch_starts_fastest_and_eases_out_in_both_directions() {
        let start = Instant::now();
        for sign in [-1., 1.] {
            let mut curve = WheelCurve::new(3. * sign, None);
            let mut frame = start;
            let mut steps = Vec::new();
            loop {
                steps.push(curve.step(frame, INTERVAL) * sign * CELL_PX);
                if !curve.presented(frame, INTERVAL) {
                    break;
                }
                assert!(steps.len() < 100, "the glide never landed");
                frame = curve.deadline.take().unwrap();
            }
            // The first frame responds with a visible part of the notch, and
            // every later frame moves less than the one before it. The landing
            // frame only takes the sub-pixel remainder.
            let (landing, gliding) = steps.split_last().unwrap();
            assert!((15.0..25.).contains(&steps[0]), "{steps:?}");
            assert!(
                gliding
                    .windows(2)
                    .all(|pair| pair[1] < pair[0] && pair[1] > 0.),
                "{steps:?}"
            );
            assert!(
                *landing > 0. && *landing < 2. * DONE_ROWS * CELL_PX,
                "{steps:?}"
            );
            assert!((steps.iter().sum::<f64>() - 3. * CELL_PX).abs() < 1e-9);
            // The tail lands within 200 ms at 60 Hz.
            assert!((8..=13).contains(&steps.len()), "{steps:?}");
        }
    }

    #[test]
    fn same_direction_input_keeps_the_speed_time_base_and_deadline() {
        let now = Instant::now();
        let mut original = WheelCurve::new(3., None);
        let visible = original.step(now, INTERVAL);
        assert!(original.presented(now, INTERVAL));
        let speed = original.speed;
        assert!(speed > 0.);

        let distance = WheelCurve::requested_distance(3., Some(&original));
        assert!((distance - (6. - visible)).abs() < 1e-12);
        let pending = WheelCurve::new(distance, Some(&original));
        assert_eq!(pending.deadline, Some(now + INTERVAL));
        assert_eq!(pending.sampled_at, Some(now));
        assert_eq!(pending.speed, speed);

        // A third notch arrives before the retargeted frame. It keeps the
        // speed from the same sampled position and adds all three rows.
        let distance = WheelCurve::requested_distance(3., Some(&pending));
        let mut newest = WheelCurve::new(distance, Some(&pending));
        assert_eq!(newest.deadline, pending.deadline);
        assert_eq!(newest.speed, speed);
        let (rest, _) = finish(&mut newest, 1.);
        assert!((visible + rest - 9.).abs() < 1e-12);
    }

    #[test]
    fn notches_before_the_first_frame_launch_as_one_glide() {
        let first = WheelCurve::new(3., None);
        let distance = WheelCurve::requested_distance(3., Some(&first));
        assert_eq!(distance, 6.);
        let joined = WheelCurve::new(distance, Some(&first));
        let fresh = WheelCurve::new(6., None);
        assert_eq!(joined.speed, fresh.speed);
        assert_eq!(joined.sampled_at, None);
    }

    #[test]
    fn reversing_discards_the_unpresented_distance_and_moves_on_the_next_frame() {
        let now = Instant::now();
        let mut original = WheelCurve::new(12., None);
        assert!(original.step(now, INTERVAL) > 0.);
        assert!(original.presented(now, INTERVAL));
        assert!(original.remaining() > 3.);

        let distance = WheelCurve::requested_distance(-3., Some(&original));
        assert_eq!(distance, -3.);
        let mut reverse = WheelCurve::new(distance, Some(&original));
        assert_eq!(reverse.deadline, None);
        let first = reverse.step(now, INTERVAL);
        let fresh = WheelCurve::new(-3., None).step(now, INTERVAL);
        assert_eq!(first, fresh);
        assert!(
            (-1.0..-0.25).contains(&first),
            "the first reverse frame should move a visible fraction of one row"
        );
        assert!(reverse.presented(now, INTERVAL));
        let (rest, _) = finish(&mut reverse, -1.);
        assert!((first + rest + 3.).abs() < 1e-12);
    }

    #[test]
    fn a_clamped_retarget_caps_the_speed_and_stops_at_the_bound() {
        let now = Instant::now();
        let mut original = WheelCurve::new(30., None);
        original.step(now, INTERVAL);
        assert!(original.presented(now, INTERVAL));
        assert!(original.speed > 0.05 / TAU_MS);
        let mut edge = WheelCurve::new(0.05, Some(&original));
        assert_eq!(edge.speed, 0.05 / TAU_MS);
        let mut total = 0.;
        let mut frames = 0;
        while let Some(frame) = edge.deadline.take() {
            total += edge.step(frame, INTERVAL);
            assert!(total <= 0.05 + 1e-12, "passed the bound: {total}");
            edge.presented(frame, INTERVAL);
            frames += 1;
            assert!(frames < 100, "the glide never landed");
        }
        assert!((total - 0.05).abs() < 1e-12);
        assert_eq!(edge.remaining(), 0.);
    }

    /// Drive notches every `gap` through the same retarget path as the window,
    /// presenting each sample at its deadline, and return the travel per frame
    /// from the first notch until the curve lands.
    fn spin(notches: u32, gap: Duration) -> Vec<f64> {
        let start = Instant::now();
        let mut curve: Option<WheelCurve> = None;
        let mut frame = start;
        let mut sent = 0;
        let mut steps = Vec::new();
        loop {
            while sent < notches && start + gap * sent <= frame {
                curve = retarget_wheel_curve(curve.as_ref(), 3., true, |rows| rows);
                sent += 1;
            }
            let Some(active) = curve.as_mut() else { break };
            steps.push(active.step(frame, INTERVAL));
            if !active.presented(frame, INTERVAL) {
                curve = None;
                if sent == notches {
                    break;
                }
            }
            frame += INTERVAL;
            assert!(steps.len() < 1000, "the glide never landed");
        }
        steps
    }

    #[test]
    fn a_wheel_turned_at_a_steady_rate_never_stops_between_notches() {
        // Easing each notch to rest within 85 ms stopped for several frames
        // between notches at 6 and 10 per second. The spring keeps moving: from
        // 10 per second every frame moves visibly, and even at 6 per second
        // the glide does not land before the next notch arrives.
        for (per_second, least_px) in [(6, 0.), (10, 1.), (15, 3.), (25, 8.)] {
            let gap = Duration::from_secs(1) / per_second;
            let steps = spin(8, gap);
            let last_notch = usize::try_from((gap * 7).as_millis() / INTERVAL.as_millis()).unwrap();
            assert!(
                steps[..=last_notch]
                    .iter()
                    .all(|step| step * CELL_PX > least_px),
                "{per_second}/s stalled: {steps:?}"
            );
            assert!((steps.iter().sum::<f64>() - 24.).abs() < 1e-9);
        }
    }

    #[test]
    fn painting_time_is_included_in_the_refresh_period() {
        let sample = Instant::now();
        let mut curve = WheelCurve::new(3., None);
        curve.step(sample, INTERVAL);
        curve.presented(sample + Duration::from_millis(7), INTERVAL);
        assert_eq!(curve.deadline, Some(sample + INTERVAL));
        let second = curve.deadline.take().unwrap();
        curve.step(second, INTERVAL);
        let late = second + Duration::from_millis(19);
        curve.presented(late, INTERVAL);
        assert_eq!(curve.deadline, Some(late));
    }

    #[test]
    fn clamp_scroll_delta_bounds_viewport_and_pending_fractions() {
        assert_eq!(clamp_scroll_delta(0, 0., 0., 10, -3.), 0.);
        assert_eq!(clamp_scroll_delta(2, 0.5, 0., 10, -5.), -2.5);
        assert_eq!(clamp_scroll_delta(8, 0.25, 0.75, 10, 5.), 1.);
        assert_eq!(clamp_scroll_delta(10, 0., 0., 10, 3.), 0.);
        assert_eq!(clamp_scroll_delta(5, 0., 0., 10, f64::NAN), 0.);
        assert_eq!(clamp_scroll_delta(5, 0., 0., 10, f64::INFINITY), 0.);
    }

    #[test]
    fn retarget_wheel_curve_accumulates_when_enabled_and_skips_zero_distance() {
        assert!(retarget_wheel_curve(None, 3., true, |_| 0.).is_none());
        assert!(retarget_wheel_curve(None, 3., true, |_| f64::NAN).is_none());
        let first = retarget_wheel_curve(None, 3., true, |d| d).unwrap();
        assert_eq!(first.remaining(), 3.);
        let accumulated = retarget_wheel_curve(Some(&first), 3., true, |d| d).unwrap();
        assert_eq!(accumulated.remaining(), 6.);
        let reversed = retarget_wheel_curve(Some(&accumulated), -2., true, |d| d).unwrap();
        assert_eq!(reversed.remaining(), -2.);
        let same_dir_unaccumulated = retarget_wheel_curve(Some(&first), 3., false, |d| d).unwrap();
        assert_eq!(same_dir_unaccumulated.remaining(), 3.);
        // Zero-row input requests nothing, even during a glide.
        assert_eq!(WheelCurve::requested_distance(0., Some(&accumulated)), 0.);
        assert!(retarget_wheel_curve(Some(&accumulated), 0., true, |d| d).is_none());
    }

    #[test]
    fn launch_speed_keeps_caps_or_launches() {
        assert_eq!(launch_speed(5., None), LAUNCH * 5. / TAU_MS);
        assert_eq!(launch_speed(5., Some(0.1)), 0.1);
        assert_eq!(launch_speed(5., Some(1.)), 5. / TAU_MS);
        assert_eq!(launch_speed(5., Some(-0.1)), LAUNCH * 5. / TAU_MS);
        assert_eq!(launch_speed(-5., Some(-1.)), -5. / TAU_MS);
        assert_eq!(launch_speed(5., Some(f64::NAN)), LAUNCH * 5. / TAU_MS);
        // A glide that has come to rest launches again.
        assert_eq!(launch_speed(5., Some(0.)), LAUNCH * 5. / TAU_MS);
    }

    #[test]
    fn only_the_first_present_of_a_glide_restarts_its_clock() {
        let start = Instant::now();
        let mut first = WheelCurve::new(3., None);
        first.step(start, INTERVAL);
        assert!(first.presented(start, INTERVAL));
        let distance = WheelCurve::requested_distance(3., Some(&first));
        let mut joined = WheelCurve::new(distance, Some(&first));
        let sample = start + INTERVAL;
        assert!(joined.step(sample, INTERVAL) > 0.);
        // A slow present while the glide is under way keeps the elapsed
        // time as motion; only a glide's first frame drops a stall.
        let late = sample + INTERVAL * 3;
        assert!(joined.presented(late, INTERVAL));
        assert_eq!(joined.deadline, Some(late));
        assert!(joined.step(late, INTERVAL) * CELL_PX > 1.);
    }

    // The oracle keeps only a viewport position and a physical destination.
    // It never uses a production curve to choose the expected destination.
    proptest::proptest! {
        #[test]
        fn painted_travel_stays_between_the_viewport_and_requested_target(
            history in 1u16..=400,
            start in 0u16..=1600,
            inputs in proptest::collection::vec((-24i8..=24, 0u8..=6, 4u8..=32), 1..40)
        ) {
            let end = f64::from(history);
            let mut pos = (f64::from(start) / 4.).min(end);
            let mut target = pos;
            let mut now = Instant::now();
            let mut curve: Option<WheelCurve> = None;
            for (quarters, frames, millis) in inputs {
                if quarters == 0 {
                    continue; // the UI ignores zero-distance input
                }
                let delta = f64::from(quarters) / 4.;
                let old = if (target - pos) * delta > 0. { target } else { pos };
                target = (old + delta).clamp(0., end);
                let row = (0..=history).rev().find(|row| f64::from(*row) <= pos).unwrap_or(0);
                curve = retarget_wheel_curve(curve.as_ref(), delta, true, |rows| {
                    clamp_scroll_delta(row.into(), pos - f64::from(row), 0., history.into(), rows)
                });
                let interval = Duration::from_millis(millis.into());
                for frame in 0..frames {
                    let before = pos;
                    paint_toward(&mut curve, &mut pos, target, &mut now, interval);
                    if frame == 0 && (target - before).abs() > 1. {
                        proptest::prop_assert!((pos - target).abs() > 1e-9);
                    }
                }
            }
            for _ in 0..64 {
                paint_toward(&mut curve, &mut pos, target, &mut now, INTERVAL);
            }
            proptest::prop_assert!(curve.is_none());
            proptest::prop_assert!((pos - target).abs() < 1e-9);
        }

        #[test]
        fn the_position_at_a_time_does_not_depend_on_the_sampling_cadence(
            tenths in -600i32..=600,
            gaps in proptest::collection::vec(1u8..=40, 1..24),
        ) {
            proptest::prop_assume!(tenths != 0);
            let distance = f64::from(tenths) / 10.;
            let start = Instant::now();
            let mut sparse = WheelCurve::new(distance, None);
            let mut dense = sparse;
            let mut sparse_pos = sparse.step(start, INTERVAL);
            let mut dense_pos = dense.step(start, INTERVAL);
            proptest::prop_assert_eq!(sparse_pos, dense_pos);
            let mut at = start;
            for gap in gaps {
                at += Duration::from_millis(gap.into());
                dense_pos += dense.step(at, INTERVAL);
            }
            sparse_pos += sparse.step(at, INTERVAL);
            if sparse.active() && dense.active() {
                proptest::prop_assert!(
                    (sparse_pos - dense_pos).abs() <= 1e-9 * distance.abs(),
                    "{} vs {}", sparse_pos, dense_pos
                );
            } else {
                // One of them landed: the other is within the landing threshold.
                proptest::prop_assert!((sparse_pos - dense_pos).abs() < DONE_ROWS);
            }
        }

        #[test]
        fn same_direction_retargets_never_pass_the_target_or_turn_back(
            first in 1u16..=400,
            inputs in proptest::collection::vec((0u16..=400, 1u8..=100, 0u8..=6, 4u8..=32), 1..24),
            negative in proptest::bool::ANY,
        ) {
            let sign = if negative { -1. } else { 1. };
            let mut now = Instant::now();
            let mut moved = 0.;
            let mut curve = WheelCurve::new(sign * f64::from(first) / 4., None);
            let mut target = curve.remaining();
            for (extra, keep, frames, millis) in inputs {
                let interval = Duration::from_millis(millis.into());
                for _ in 0..frames {
                    if let Some(at) = curve.deadline.take() {
                        now = now.max(at);
                    } else {
                        now += interval;
                    }
                    let step = curve.step(now, interval);
                    proptest::prop_assert!(step * sign >= 0., "turned back by {}", step);
                    moved += step;
                    proptest::prop_assert!((target - moved) * sign >= -1e-9, "passed {} at {}", target, moved);
                    curve.presented(now, interval);
                }
                // Same-direction notch, optionally shortened by the history's
                // end to `keep` percent of the requested distance.
                let requested = WheelCurve::requested_distance(sign * f64::from(extra) / 4., Some(&curve));
                let bounded = requested * f64::from(keep) / 100.;
                if bounded * sign <= 0. {
                    continue;
                }
                let before = curve.speed;
                let next = WheelCurve::new(bounded, Some(&curve));
                if curve.sampled_at.is_some() && curve.active() && keep == 100 && extra > 0 {
                    // Lengthening the glide keeps its speed exactly.
                    proptest::prop_assert_eq!(next.speed, before);
                }
                proptest::prop_assert!(next.speed * sign > 0.);
                proptest::prop_assert!(next.speed.abs() <= bounded.abs() / TAU_MS);
                curve = next;
                target = moved + bounded;
            }
        }
    }

    fn paint_toward(
        active: &mut Option<WheelCurve>,
        pos: &mut f64,
        target: f64,
        now: &mut Instant,
        interval: Duration,
    ) {
        let Some(curve) = active.as_mut() else { return };
        *now = (*now + interval).max(curve.deadline.take().unwrap_or(*now));
        let before = *pos;
        *pos += curve.step(*now, interval);
        assert!(*pos >= before.min(target) - 1e-9 && *pos <= before.max(target) + 1e-9);
        if !curve.presented(*now, interval) {
            *active = None;
        }
    }
}
