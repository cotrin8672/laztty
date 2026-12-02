use laztty_core::SelectionKind;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::GetDoubleClickTime, WindowsAndMessaging::*},
};

#[derive(Default)]
pub struct Clicks {
    last: Option<(u32, i32, i32, u8)>,
}

impl Clicks {
    pub fn at(&mut self, x: i32, y: i32) -> SelectionKind {
        unsafe {
            self.advance(
                GetMessageTime() as u32,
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
                    && x.abs_diff(px) <= dx as u32
                    && y.abs_diff(py) <= dy as u32 =>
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

pub const BLINK_TIMER: usize = 0x1a28;
pub struct Blink {
    pub visible: bool,
    period: u32,
    position: Option<(u16, u16)>,
}
impl Default for Blink {
    fn default() -> Self {
        Self {
            visible: true,
            period: 0,
            position: None,
        }
    }
}
impl Blink {
    pub fn sync(&mut self, hwnd: HWND, position: Option<(u16, u16)>, period: u32) {
        if self.position == position && self.period == period {
            return;
        }
        self.stop(hwnd);
        self.position = position;
        if position.is_some() && period != 0 {
            self.period = period;
            unsafe {
                SetTimer(hwnd, BLINK_TIMER, period, None);
            }
        }
    }
    pub fn tick(&mut self) -> bool {
        if self.period == 0 {
            return false;
        }
        self.visible = !self.visible;
        true
    }
    pub fn on_input(&mut self, hwnd: HWND) -> bool {
        let hidden = !self.visible;
        self.visible = true;
        if self.period != 0 {
            unsafe {
                SetTimer(hwnd, BLINK_TIMER, self.period, None);
            }
        }
        hidden
    }
    pub fn stop(&mut self, hwnd: HWND) {
        if self.period != 0 {
            unsafe {
                KillTimer(hwnd, BLINK_TIMER);
            }
        }
        self.visible = true;
        self.period = 0;
        self.position = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
