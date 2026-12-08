use std::time::{Duration, Instant};
use winit::event::MouseScrollDelta;

const NOTCH_ROWS: f64 = 3.;
const NOTCH_DURATION: Duration = Duration::from_millis(78);
const MIN_DURATION: Duration = Duration::from_millis(45);
const MAX_DURATION: Duration = Duration::from_millis(85);

pub(crate) fn is_notched(delta: MouseScrollDelta) -> bool {
    matches!(delta, MouseScrollDelta::LineDelta(_, y)
        if y.is_finite() && y != 0. && y == y.trunc())
}

#[derive(Clone, Copy)]
pub(crate) struct WheelCurve {
    distance: f64,
    duration: Duration,
    carried_velocity: Option<f64>,
    elapsed: Duration,
    started: Option<Instant>,
    sampled_at: Option<Instant>,
    pub(crate) deadline: Option<Instant>,
}

impl WheelCurve {
    pub(crate) fn requested_distance(rows: f64, previous: Option<&Self>) -> f64 {
        previous
            .filter(|old| old.distance * rows > 0.)
            .map_or(rows, |old| rows + old.remaining())
    }

    /// Start from the presented position. The caller bounds the signed distance
    /// to the available history before constructing the curve.
    pub(crate) fn new(distance: f64, previous: Option<&Self>) -> Self {
        debug_assert!(distance.is_finite() && distance != 0.);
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

    pub(crate) fn remaining(&self) -> f64 {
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

    pub(crate) fn step(&mut self, now: Instant, interval: Duration) -> f64 {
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

    pub(crate) fn presented(&mut self, now: Instant, interval: Duration) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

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
}
