use laztty_terminal_api::SelectionKind;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::GetDoubleClickTime, WindowsAndMessaging::*};

#[derive(Default)]
pub struct Clicks {
    last: Option<(u32, i32, i32, u8)>,
}

impl Clicks {
    pub fn at(&mut self, x: i32, y: i32) -> SelectionKind {
        // SAFETY: `GetMessageTime` and `GetDoubleClickTime`/`GetSystemMetrics` take only value parameters.
        unsafe {
            self.advance(
                GetMessageTime().cast_unsigned(),
                x,
                y,
                GetDoubleClickTime(),
                GetSystemMetrics(SM_CXDOUBLECLK) / 2,
                GetSystemMetrics(SM_CYDOUBLECLK) / 2,
            )
        }
    }
    fn advance(
        &mut self,
        time: u32,
        x: i32,
        y: i32,
        delay: u32,
        dx: i32,
        dy: i32,
    ) -> SelectionKind {
        let count = match self.last {
            Some((old, px, py, n))
                if n < 3
                    && time.wrapping_sub(old) <= delay
                    && x.abs_diff(px) <= u32::try_from(dx).unwrap_or(0)
                    && y.abs_diff(py) <= u32::try_from(dy).unwrap_or(0) =>
            {
                n + 1
            }
            _ => 1,
        };
        self.last = Some((time, x, y, count));
        match count {
            2 => SelectionKind::Word,
            3 => SelectionKind::Line,
            _ => SelectionKind::Simple,
        }
    }
}

pub fn take_due(deadline: &mut Option<Instant>, now: Instant) -> bool {
    if deadline.is_some_and(|deadline| deadline <= now) {
        *deadline = None;
        true
    } else {
        false
    }
}

pub struct Blink {
    pub visible: bool,
    period: u32,
    position: Option<(u16, u16)>,
    deadline: Option<Instant>,
}
impl Default for Blink {
    fn default() -> Self {
        Self {
            visible: true,
            period: 0,
            position: None,
            deadline: None,
        }
    }
}
impl Blink {
    pub fn sync(&mut self, now: Instant, position: Option<(u16, u16)>, period: u32) {
        let period = if position.is_some() && period != 0 {
            period.clamp(USER_TIMER_MINIMUM, USER_TIMER_MAXIMUM)
        } else {
            0
        };
        if self.position == position && self.period == period {
            return;
        }
        self.stop();
        self.position = position;
        if period != 0 {
            self.period = period;
            self.deadline = Some(now + Duration::from_millis(u64::from(period)));
        }
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        if !take_due(&mut self.deadline, now) {
            return false;
        }
        self.visible = !self.visible;
        // Coalesce delayed ticks rather than replaying every missed blink.
        self.deadline = Some(now + Duration::from_millis(u64::from(self.period)));
        true
    }
    pub fn on_input(&mut self, now: Instant) -> bool {
        let hidden = !self.visible;
        self.visible = true;
        if self.period != 0 {
            self.deadline = Some(now + Duration::from_millis(u64::from(self.period)));
        }
        hidden
    }
    pub fn stop(&mut self) {
        self.visible = true;
        self.period = 0;
        self.position = None;
        self.deadline = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_debounce_fires_once_after_the_last_change() {
        let start = Instant::now();
        let delay = Duration::from_millis(150);
        let mut deadline = Some(start + delay);
        assert!(!take_due(&mut deadline, start + Duration::from_millis(100)));
        deadline = Some(start + Duration::from_millis(100) + delay);
        assert!(!take_due(&mut deadline, start + delay));
        assert!(take_due(&mut deadline, start + Duration::from_millis(250)));
        assert_eq!(deadline, None);
        assert!(!take_due(&mut deadline, start + Duration::from_secs(5)));
    }

    #[test]
    fn blink_keeps_its_cadence_across_paints_and_coalesces_late_ticks() {
        let start = Instant::now();
        let period = Duration::from_millis(500);
        let mut blink = Blink::default();
        blink.sync(start, Some((2, 3)), 500);
        blink.sync(start + Duration::from_millis(400), Some((2, 3)), 500);
        assert_eq!(blink.next_deadline(), Some(start + period));
        assert!(!blink.tick(start + Duration::from_millis(499)));
        assert!(blink.tick(start + period));
        assert!(!blink.visible);
        let late = start + Duration::from_secs(10);
        assert!(blink.tick(late));
        assert!(blink.visible);
        assert_eq!(blink.next_deadline(), Some(late + period));
        assert!(!blink.tick(late));
    }

    #[test]
    fn blink_input_resets_the_deadline_and_stop_removes_all_wakeups() {
        let start = Instant::now();
        let mut blink = Blink::default();
        blink.sync(start, Some((2, 3)), 500);
        assert!(blink.tick(start + Duration::from_millis(500)));
        assert!(blink.on_input(start + Duration::from_millis(700)));
        assert!(blink.visible);
        assert_eq!(
            blink.next_deadline(),
            Some(start + Duration::from_millis(1200))
        );
        blink.stop();
        assert_eq!(blink.next_deadline(), None);
        assert!(!blink.tick(start + Duration::from_secs(10)));
        assert!(!blink.on_input(start + Duration::from_secs(10)));
        assert_eq!(blink.next_deadline(), None);
        blink.sync(start, None, 500);
        assert_eq!(blink.next_deadline(), None);
    }

    #[test]
    fn blink_preserves_the_previous_windows_timer_limits() {
        let start = Instant::now();
        let mut blink = Blink::default();
        blink.sync(start, Some((0, 0)), 1);
        assert_eq!(
            blink.next_deadline(),
            Some(start + Duration::from_millis(10))
        );
        blink.sync(start, Some((0, 0)), u32::MAX);
        assert_eq!(
            blink.next_deadline(),
            Some(start + Duration::from_millis(2_147_483_647))
        );
        blink.sync(start, Some((0, 0)), 0);
        assert_eq!(blink.next_deadline(), None);
    }

    #[test]
    fn multi_clicks_require_same_area_and_system_delay() {
        let mut click = Clicks::default();
        assert!(matches!(
            click.advance(100, 2, 2, 500, 2, 2),
            SelectionKind::Simple
        ));
        assert!(matches!(
            click.advance(250, 3, 2, 500, 2, 2),
            SelectionKind::Word
        ));
        assert!(matches!(
            click.advance(400, 3, 3, 500, 2, 2),
            SelectionKind::Line
        ));
        assert!(matches!(
            click.advance(420, 3, 3, 500, 2, 2),
            SelectionKind::Simple
        ));
        assert!(matches!(
            click.advance(940, 3, 3, 500, 2, 2),
            SelectionKind::Simple
        ));
        assert!(matches!(
            click.advance(950, 8, 3, 500, 2, 2),
            SelectionKind::Simple
        ));
    }
}
