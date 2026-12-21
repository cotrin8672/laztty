use std::time::{Duration, Instant};

const NOTCH_ROWS: f64 = 3.;
const NOTCH_DURATION: Duration = Duration::from_millis(78);
const MIN_DURATION: Duration = Duration::from_millis(45);
const MAX_DURATION: Duration = Duration::from_millis(85);

#[derive(Clone, Copy, Debug)]
pub struct WheelCurve {
    distance: f64,
    duration: Duration,
    carried_velocity: Option<f64>,
    elapsed: Duration,
    started: Option<Instant>,
    sampled_at: Option<Instant>,
    pub deadline: Option<Instant>,
}

impl WheelCurve {
    pub fn requested_distance(rows: f64, previous: Option<&Self>) -> f64 {
        previous
            .filter(|old| old.distance * rows > 0.)
            .map_or(rows, |old| rows + old.remaining())
    }

    /// Start from the presented position. The caller bounds the signed distance
    /// to the available history before constructing the curve.
    pub fn new(distance: f64, previous: Option<&Self>) -> Self {
        if !distance.is_finite() || distance == 0. {
            return Self {
                distance: 0.,
                duration: NOTCH_DURATION,
                elapsed: NOTCH_DURATION,
                started: None,
                sampled_at: None,
                carried_velocity: None,
                deadline: None,
            };
        }
        let (carried_velocity, deadline) = match previous {
            Some(old) if old.distance * distance > 0. => (
                old.started.map(|_| old.velocity()).or(old.carried_velocity),
                old.deadline,
            ),
            // Start moving in the new direction without a large first-frame jump.
            _ => (None, None),
        };
        let preferred = (NOTCH_DURATION.as_secs_f64() * (distance.abs() / NOTCH_ROWS).sqrt())
            .clamp(MIN_DURATION.as_secs_f64(), MAX_DURATION.as_secs_f64());
        // In a monotone cubic with zero end velocity, the starting speed
        // cannot exceed three times the average speed. Decelerate sooner near an edge.
        let duration = carried_velocity
            .filter(|velocity| *velocity != 0.)
            .map_or(preferred, |velocity| {
                preferred.min(3. * distance.abs() / velocity.abs())
            });
        Self {
            distance,
            duration: Duration::from_secs_f64(duration).max(Duration::from_nanos(1)),
            carried_velocity,
            elapsed: Duration::ZERO,
            started: None,
            sampled_at: None,
            deadline,
        }
    }

    fn fraction(&self) -> f64 {
        self.elapsed.as_secs_f64() / self.duration.as_secs_f64()
    }

    pub fn remaining(&self) -> f64 {
        self.distance - self.position()
    }

    fn slope(&self) -> f64 {
        self.carried_velocity.map_or(1., |velocity| {
            (velocity.abs() * self.duration.as_secs_f64() / self.distance.abs()).min(3.)
        })
    }

    fn position(&self) -> f64 {
        if self.elapsed == self.duration {
            return self.distance;
        }
        let t = self.fraction();
        let remaining = 1. - t;
        let leftover = remaining * remaining * (remaining + (3. - self.slope()) * t);
        self.distance * (1. - leftover.clamp(0., 1.))
    }

    fn velocity(&self) -> f64 {
        let t = self.fraction();
        let slope = self.slope();
        let remaining = 1. - t;
        let derivative = remaining * (slope * remaining + (6. - 2. * slope) * t);
        self.distance * derivative / self.duration.as_secs_f64()
    }

    pub fn step(&mut self, now: Instant, interval: Duration) -> f64 {
        let before = self.position();
        // Even a delayed initial redraw begins with an intermediate frame.
        let elapsed = self.started.map_or_else(
            || interval.min(self.duration / 2),
            |start| now.saturating_duration_since(start),
        );
        self.elapsed = self.elapsed.max(elapsed).min(self.duration);
        self.sampled_at = Some(now);
        self.position() - before
    }

    pub fn presented(&mut self, now: Instant, interval: Duration) -> bool {
        if self.elapsed == self.duration {
            self.deadline = None;
            return false;
        }
        // Drawing (or fetching an attached frame) already consumed part of
        // this refresh period. Only wait for the part that remains.
        let sample = self.sampled_at.unwrap_or(now);
        let started = *self.started.get_or_insert_with(|| {
            let first = if now.saturating_duration_since(sample) > interval {
                now
            } else {
                sample
            };
            first.checked_sub(self.elapsed).unwrap_or(first)
        });
        self.deadline = Some((sample + interval).min(started + self.duration).max(now));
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

    fn finish(curve: &mut WheelCurve, direction: f64) -> (f64, usize) {
        let mut total = 0.;
        let mut count = 0;
        while let Some(now) = curve.deadline.take() {
            let step = curve.step(now, INTERVAL);
            assert!(step * direction >= 0., "curve changed direction");
            total += step;
            count += 1;
            assert!(count < 16, "curve did not settle on time");
            curve.presented(now, INTERVAL);
        }
        (total, count)
    }

    #[test]
    fn each_notch_travels_three_rows_even_when_the_first_present_is_late() {
        let delayed = Instant::now() + Duration::from_secs(5);
        for direction in [1., -1.] {
            let mut curve = WheelCurve::new(3. * direction, None);
            assert_eq!(curve.duration, NOTCH_DURATION);
            let first = curve.step(delayed, INTERVAL);
            assert!(first * direction > 0. && first.abs() < 3.);
            let presented_at = delayed + Duration::from_secs(5);
            assert_eq!(curve.step(presented_at, INTERVAL), 0.);
            assert!(curve.presented(presented_at, INTERVAL));
            let (rest, frames) = finish(&mut curve, direction);
            assert!((first + rest - 3. * direction).abs() < 1e-12);
            assert!(frames > 1);
            assert_eq!(curve.remaining(), 0.);
        }
    }

    #[test]
    fn same_direction_input_preserves_the_last_presented_speed_and_deadline() {
        let now = Instant::now();
        let mut original = WheelCurve::new(3., None);
        let visible = original.step(now, INTERVAL);
        assert!(original.presented(now, INTERVAL));
        let velocity = original.velocity();
        assert!(velocity > 0.);

        let distance = WheelCurve::requested_distance(3., Some(&original));
        let pending = WheelCurve::new(distance, Some(&original));
        assert_eq!(pending.deadline, Some(now + INTERVAL));
        assert!(pending.duration > original.duration);
        assert!((pending.velocity() - velocity).abs() < 1e-12);

        // A third notch arrives before the retargeted frame. It keeps the
        // velocity from the same presented position and adds all three rows.
        let distance = WheelCurve::requested_distance(3., Some(&pending));
        let mut newest = WheelCurve::new(distance, Some(&pending));
        assert_eq!(newest.deadline, pending.deadline);
        assert_eq!(newest.duration, MAX_DURATION);
        assert!((newest.velocity() - velocity).abs() < 1e-12);
        let (rest, _) = finish(&mut newest, 1.);
        assert!((visible + rest - 9.).abs() < 1e-12);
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
    fn a_clamped_retarget_shortens_its_duration_and_stops_at_the_bound() {
        let now = Instant::now();
        let mut original = WheelCurve::new(3., None);
        original.step(now, INTERVAL);
        assert!(original.presented(now, INTERVAL));
        let mut edge = WheelCurve::new(0.05, Some(&original));
        assert!(edge.duration < INTERVAL);
        assert!((edge.velocity() - original.velocity()).abs() < 1e-4);
        let (rest, _) = finish(&mut edge, 1.);
        assert!((rest - 0.05).abs() < 1e-12);
        assert_eq!(edge.remaining(), 0.);
    }

    #[test]
    fn duration_stays_short_for_small_and_large_movements() {
        assert_eq!(
            WheelCurve::new(0.5, None).duration,
            Duration::from_millis(45),
        );
        assert_eq!(
            WheelCurve::new(60., None).duration,
            Duration::from_millis(85),
        );
    }

    #[test]
    fn a_sixty_hertz_notch_moves_in_subrow_steps_without_a_long_tail() {
        let mut curve = WheelCurve::new(3., None);
        let mut frame = Instant::now();
        let mut visible = vec![0];
        loop {
            curve.step(frame, INTERVAL);
            visible.push((curve.position() * 22.).round() as i32);
            if !curve.presented(frame, INTERVAL) {
                break;
            }
            frame = curve.deadline.take().unwrap();
        }
        assert_eq!(visible.last(), Some(&66));
        assert!(visible.len() >= 6);
        assert!(
            visible
                .windows(2)
                .all(|pair| (1..=22).contains(&(pair[1] - pair[0])))
        );
    }

    #[test]
    fn one_notch_presents_intermediate_pixels_in_both_directions() {
        let start = Instant::now();
        for sign in [-1, 1] {
            let mut curve = WheelCurve::new(3. * f64::from(sign), None);
            let mut position = 0.;
            for (index, expected) in [16, 34, 50, 62, 66].into_iter().enumerate() {
                let sample = start + INTERVAL * index as u32;
                position += curve.step(sample, INTERVAL);
                assert_eq!((22. * position).round() as i32, sign * expected);
                assert_eq!(curve.presented(sample, INTERVAL), expected != 66);
            }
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
            for _ in 0..32 {
                paint_toward(&mut curve, &mut pos, target, &mut now, INTERVAL);
            }
            proptest::prop_assert!(curve.is_none());
            proptest::prop_assert!((pos - target).abs() < 1e-9);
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
