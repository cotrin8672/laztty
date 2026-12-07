use crate::{Screen, Scroll, TerminalSession};

impl TerminalSession {
    /// Scroll history in rows, retaining the fraction for pixel placement.
    pub fn scroll_precise(&self, rows: f64) -> bool {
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
        drop(screen);
        if changed {
            self.shared.dirty();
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
    use super::scroll_position;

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
}
