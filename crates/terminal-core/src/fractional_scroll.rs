use crate::{Screen, Scroll, TerminalSession};

impl TerminalSession {
    /// Limit a pending history movement from the current fractional viewport.
    pub fn clamp_scroll_delta(&self, rows: f64) -> f64 {
        if !rows.is_finite() || rows == 0. {
            return 0.;
        }
        let display = self.latest_display();
        let max = display.scroll_limit as f64;
        let position =
            (display.frame.scroll_offset as f64 + display.frame.scroll_fraction).min(max);
        rows.clamp(-position, max - position)
    }

    /// Scroll history in rows, retaining the fraction for pixel placement.
    pub fn scroll_precise(&self, rows: f64) -> bool {
        self.worker.update(true, move |screen| {
            let changed = screen.scroll_precise(rows);
            (changed, changed)
        })
    }

    /// Move during an existing paint, which presents the changed viewport.
    pub fn scroll_precise_for_frame(&self, rows: f64) -> bool {
        self.worker.update(false, move |screen| {
            let changed = screen.scroll_precise(rows);
            (changed, changed)
        })
    }

    /// Apply a wheel step against the current modes, which may differ from
    /// the most recently displayed frame in an attached GUI.
    pub fn scroll_history_for_frame(&self, rows: f64, shift: bool) -> bool {
        self.worker.update(false, move |screen| {
            let changed = screen.scroll_history(rows, shift);
            (changed, changed)
        })
    }

    /// Apply an animation step on the terminal thread. The receiver becomes
    /// ready after the updated viewport can be painted.
    pub fn schedule_history_scroll(
        &self,
        rows: f64,
        shift: bool,
        copy_mode: bool,
    ) -> std::sync::mpsc::Receiver<()> {
        self.worker.schedule_redraw(move |screen| {
            if copy_mode {
                screen.scroll_precise(rows)
            } else {
                screen.scroll_history(rows, shift)
            }
        })
    }

    pub fn scroll_fraction(&self) -> f64 {
        self.latest_display().frame.scroll_fraction
    }
}

impl Screen {
    pub(crate) fn scroll_history(&mut self, rows: f64, shift: bool) -> bool {
        let modes = self.ghostty.native().modes();
        if modes.alternate_screen || (modes.mouse_reporting && !shift) {
            return false;
        }
        self.scroll_precise(rows)
    }

    pub(crate) fn set_scroll(&mut self, action: Scroll) -> bool {
        let fraction = std::mem::take(&mut self.scroll_fraction);
        let old = self.ghostty.scroll_offset();
        if !matches!(action, Scroll::Bottom) || old != 0 {
            self.ghostty.scroll(action);
        }
        fraction != 0.0 || self.ghostty.scroll_offset() != old
    }

    fn scroll_precise(&mut self, rows: f64) -> bool {
        if !rows.is_finite() || rows == 0. {
            return false;
        }
        let before = self.ghostty.scroll_offset();
        let max = self.ghostty.max_scroll_offset();
        let old_fraction = self.scroll_fraction;
        let (requested, fraction) = scroll_position(before, max, old_fraction, rows);
        let whole = requested as i64 - before as i64;
        if whole != 0 {
            let delta = whole.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            self.ghostty.scroll(Scroll::Delta(delta));
        }
        let offset = self.ghostty.scroll_offset();
        self.scroll_fraction = if offset == requested { fraction } else { 0. };
        let changed = before != offset || old_fraction != self.scroll_fraction;
        if changed {
            self.ghostty.release_render_hold();
        }
        changed
    }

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
    use crate::Size;
    use std::sync::mpsc;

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
        let (notify, events) = mpsc::channel();
        let session = TerminalSession::test_session(
            || {
                let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
                screen.write_output(b"A\r\nB\r\nC\r\nD\r\nE");
                screen
            },
            move |_| {
                notify.send(()).unwrap();
            },
            crossbeam_channel::never(),
            mpsc::channel().0,
        );
        let max = session.latest_display().scroll_limit as f64;
        assert!(max >= 2.);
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

        session.test_write(b"\x1b[?1000h");
        assert!(session.modes().mouse_reporting);
        assert!(!session.scroll_history_for_frame(-0.25, false));
        assert_eq!(session.scroll_fraction(), 0.5);
        assert!(session.scroll_history_for_frame(-0.25, true));
        assert_eq!(session.scroll_fraction(), 0.25);

        session.test_write(b"\x1b[?1000l\x1b[?1049h");
        assert!(session.modes().alternate_screen);
        assert!(!session.scroll_history_for_frame(1., true));
        assert_eq!(session.scroll_fraction(), 0.);
    }
}
