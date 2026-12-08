use crate::{Screen, Scroll, TerminalSession};

impl TerminalSession {
    /// Limit a pending history movement from the current fractional viewport.
    pub fn clamp_scroll_delta(&self, rows: f64) -> f64 {
        if !rows.is_finite() || rows == 0. {
            return 0.;
        }
        let screen = self.shared.screen.lock().unwrap();
        let max = screen.ghostty.max_scroll_offset() as f64;
        let position = (screen.ghostty.scroll_offset() as f64 + screen.scroll_fraction).min(max);
        rows.clamp(-position, max - position)
    }

    /// Scroll history in rows, retaining the fraction for pixel placement.
    pub fn scroll_precise(&self, rows: f64) -> bool {
        let changed = self.scroll_precise_for_frame(rows);
        if changed {
            self.shared.dirty();
        }
        changed
    }

    /// Move during an existing paint, which presents the changed viewport.
    pub fn scroll_precise_for_frame(&self, rows: f64) -> bool {
        if !rows.is_finite() || rows == 0. {
            return false;
        }
        let mut screen = self.shared.screen.lock().unwrap();
        let before = screen.ghostty.scroll_offset();
        let max = screen.ghostty.max_scroll_offset();
        let old_fraction = screen.scroll_fraction;
        let (requested, fraction) = scroll_position(before, max, old_fraction, rows);
        let whole = requested as i64 - before as i64;
        if whole != 0 {
            let delta = whole.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            screen.ghostty.scroll(Scroll::Delta(delta));
        }
        let offset = screen.ghostty.scroll_offset();
        screen.scroll_fraction = if offset == requested { fraction } else { 0. };
        let changed = before != offset || old_fraction != screen.scroll_fraction;
        if changed {
            screen.ghostty.release_render_hold();
        }
        changed
    }

    pub fn scroll_fraction(&self) -> f64 {
        self.shared.screen.lock().unwrap().scroll_fraction
    }
}

impl Screen {
    pub(crate) fn normalize_scroll_fraction(&mut self) {
        if self.scroll_fraction != 0.
            && self.ghostty.scroll_offset() >= self.ghostty.max_scroll_offset()
        {
            self.scroll_fraction = 0.;
        }
    }
}

fn scroll_position(offset: usize, max: usize, fraction: f64, delta: f64) -> (usize, f64) {
    let change = fraction + delta;
    let nearest = change.round();
    // Winit supplies line motion as f32. Snap arithmetic noise at an exact row.
    let change = if (change - nearest).abs() <= f64::from(f32::EPSILON) * change.abs().max(1.) {
        nearest
    } else {
        change
    };
    let clamped = (offset as f64 + change).clamp(0., max as f64);
    let whole = clamped.floor() as usize;
    (whole, clamped - whole as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Shared, Size};
    use std::sync::{Arc, Mutex, mpsc};

    #[test]
    fn scroll_fraction_reverses_and_discards_boundary_overflow() {
        assert_eq!(scroll_position(0, 5, 0., 0.75), (0, 0.75));
        assert_eq!(scroll_position(0, 5, 0.75, 0.75), (1, 0.5));
        assert_eq!(scroll_position(1, 5, 0.5, -0.75), (0, 0.75));
        assert_eq!(scroll_position(0, 5, 0.75, -3.), (0, 0.));
        assert_eq!(scroll_position(4, 5, 0.75, 3.), (5, 0.));
        assert_eq!(scroll_position(5, 5, 0., -0.25), (4, 0.75));
        assert_eq!(scroll_position(0, 0, 0., 3.), (0, 0.));
    }

    #[test]
    fn thirds_from_winit_accumulate_to_exact_rows_in_both_directions() {
        let third = f64::from(1_f32 / 3.);
        let mut position = (2, 0.);
        for _ in 0..3 {
            position = scroll_position(position.0, 5, position.1, third);
        }
        assert_eq!(position, (3, 0.));
        for _ in 0..3 {
            position = scroll_position(position.0, 5, position.1, -third);
        }
        assert_eq!(position, (2, 0.));
    }

    #[test]
    fn scroll_snaps_at_the_precision_limit_and_scales_it_for_multiple_rows() {
        let epsilon = f64::from(f32::EPSILON);
        assert_eq!(scroll_position(2, 10, 0., 1. - epsilon), (3, 0.));
        assert_eq!(
            scroll_position(2, 10, 0., 1. - 2. * epsilon),
            (2, 1. - 2. * epsilon),
        );
        assert_eq!(scroll_position(2, 10, 0., 3. + 2. * epsilon), (5, 0.));
        assert_eq!(scroll_position(5, 10, 0., -3. - 2. * epsilon), (2, 0.));
    }

    #[test]
    fn in_frame_scroll_clamps_at_fractional_edges_and_reuses_the_current_paint() {
        let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        screen.write_output(b"A\r\nB\r\nC\r\nD\r\nE");
        let max = screen.ghostty.max_scroll_offset() as f64;
        assert!(max >= 2.);
        let (notify, events) = mpsc::channel();
        let session = TerminalSession {
            #[cfg(windows)]
            interrupt: None,
            shared: Arc::new(Shared {
                screen: Mutex::new(screen),
                notify: Box::new(move |_| {
                    notify.send(()).unwrap();
                }),
                pending: Default::default(),
                output_interval_ns: Default::default(),
                user_input: Default::default(),
                ended: Default::default(),
            }),
            master: Default::default(),
            writer: mpsc::channel().0,
            killer: Default::default(),
        };
        assert_eq!(session.clamp_scroll_delta(-4.), 0.);
        assert_eq!(session.clamp_scroll_delta(100.), max);
        assert!(session.scroll_precise_for_frame(max - 0.25));
        assert_eq!(session.clamp_scroll_delta(4.), 0.25);
        assert!(session.scroll_precise_for_frame(0.25));
        assert_eq!(session.clamp_scroll_delta(4.), 0.);
        assert!(events.try_recv().is_err());
        assert!(session.scroll_precise(-0.5));
        assert_eq!(events.try_recv(), Ok(()));
        assert_eq!(session.scroll_fraction(), 0.5);
    }
}
