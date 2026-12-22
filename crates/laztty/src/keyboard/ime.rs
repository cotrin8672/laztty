use laztty_terminal_api::{Frame, Rgb};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::Ime::{
            CPS_CANCEL, GCS_CURSORPOS, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
            ImmReleaseContext, NI_COMPOSITIONSTR,
        },
        WindowsAndMessaging::{WM_KEYDOWN, WM_SYSKEYDOWN},
    },
};

pub(crate) struct Preedit {
    text: String,
    caret: usize,
    target: Option<Range<usize>>,
}

impl Preedit {
    pub(crate) fn paint(&self, frame: &mut Frame, color: Option<Rgb>) {
        let color = color.unwrap_or(frame.cursor_bg);
        frame.show_preedit_clause(&self.text, self.caret, self.target.clone(), color);
    }
}

/// Shared leader state read by the Windows message pump hook to skip
/// `TranslateMessage` while awaiting the next key after `<leader>`.
#[derive(Default)]
pub(crate) struct LeaderImeGate {
    hwnd: Cell<usize>,
    leader_deadline: Cell<Option<Instant>>,
    webview_focused: Cell<bool>,
    skipped_keys: RefCell<VecDeque<(u32, Instant)>>,
}

impl LeaderImeGate {
    pub(crate) fn bind(&self, hwnd: HWND) {
        self.hwnd.set(hwnd as usize);
    }

    pub(crate) fn sync(&self, leader_deadline: Option<Instant>, webview_focused: bool) {
        let was_active = self.leader_deadline.replace(leader_deadline).is_some();
        if was_active && leader_deadline.is_none() {
            self.skipped_keys.borrow_mut().clear();
        }
        self.webview_focused.set(webview_focused);
    }

    pub(crate) fn should_bypass(&self, hwnd: HWND, message: u32, now: Instant) -> bool {
        self.hwnd.get() == hwnd as usize
            && matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN)
            && !self.webview_focused.get()
            && self.leader_deadline.get().is_some_and(|end| now < end)
    }

    fn prune_skipped(queue: &mut VecDeque<(u32, Instant)>, now: Instant) {
        queue.retain(|(_, at)| now.saturating_duration_since(*at) < Duration::from_secs(30));
    }

    pub(crate) fn mark_skipped(&self, scan: u32) {
        self.mark_skipped_at(scan, Instant::now());
    }

    pub(crate) fn take_skipped(&self, scan: u32) -> bool {
        self.take_skipped_at(scan, Instant::now())
    }

    fn mark_skipped_at(&self, scan: u32, now: Instant) {
        let mut queue = self.skipped_keys.borrow_mut();
        Self::prune_skipped(&mut queue, now);
        if queue.len() == 8 {
            queue.pop_front();
        }
        queue.push_back((scan, now));
    }

    fn take_skipped_at(&self, scan: u32, now: Instant) -> bool {
        let mut queue = self.skipped_keys.borrow_mut();
        Self::prune_skipped(&mut queue, now);
        let Some(index) = queue.iter().position(|(pending, _)| *pending == scan) else {
            return false;
        };
        queue.remove(index);
        true
    }

    #[cfg(test)]
    pub(crate) fn skipped_pending(&self) -> bool {
        !self.skipped_keys.borrow().is_empty()
    }
}

pub(crate) fn cancel_ime_composition(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `hwnd` is live; any non-null `HIMC` is released with `ImmReleaseContext`.
    unsafe {
        let imc = ImmGetContext(hwnd);
        if !imc.is_null() {
            ImmNotifyIME(imc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            ImmReleaseContext(hwnd, imc);
        }
    }
}

pub(super) fn preedit(text: String, cursor: Option<(usize, usize)>, hwnd: HWND) -> Option<Preedit> {
    if text.is_empty() {
        return None;
    }
    let units = text.encode_utf16().count();
    let range = cursor.and_then(|(start, end)| {
        Some(text.get(..start)?.encode_utf16().count()..text.get(..end)?.encode_utf16().count())
    });
    let target = range.clone().filter(|r| !r.is_empty() && r.len() != units);
    // With a selected clause, rune-window's range doesn't include the separate
    // insertion caret. IMM reports it in UTF-16 units.
    let mut caret = range.map_or(units, |r| r.start);
    // SAFETY: `hwnd` is live; any non-null `HIMC` is released with `ImmReleaseContext`.
    unsafe {
        let imc = ImmGetContext(hwnd);
        if !imc.is_null() {
            let native = ImmGetCompositionStringW(imc, GCS_CURSORPOS, null_mut(), 0);
            if native >= 0 {
                caret = usize::try_from(native).unwrap_or(0);
            }
            ImmReleaseContext(hwnd, imc);
        }
    }
    Some(Preedit {
        text,
        caret,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};

    #[test]
    fn skipped_queue_keeps_only_the_eight_newest_markers() {
        let gate = LeaderImeGate::default();
        for scan in 0..9 {
            gate.mark_skipped(scan);
        }
        assert!(!gate.take_skipped(0));
        for scan in 1..9 {
            assert!(gate.take_skipped(scan), "marker {scan}");
        }
        assert!(!gate.skipped_pending());
    }

    #[test]
    fn skipped_markers_expire_through_public_operations_at_exactly_thirty_seconds() {
        let base = Instant::now();
        let gate = LeaderImeGate::default();
        gate.mark_skipped_at(1, base);
        assert!(gate.take_skipped_at(1, base + Duration::from_secs(29)));
        gate.mark_skipped_at(1, base);
        gate.mark_skipped_at(2, base + Duration::from_secs(20));
        assert!(!gate.take_skipped_at(1, base + Duration::from_secs(30)));
        assert!(
            gate.take_skipped_at(2, base + Duration::from_secs(30)),
            "expired lookup must keep a younger marker"
        );
        gate.mark_skipped_at(1, base);
        assert!(!gate.take_skipped_at(1, base + Duration::from_secs(30)));
        // Fill the queue to capacity with fresh markers followed by one expired
        // marker. Pruning on mark must remove the expired one without evicting
        // the oldest fresh marker via the 8-item cap.
        for scan in 10..17 {
            gate.mark_skipped_at(scan, base + Duration::from_secs(20));
        }
        gate.mark_skipped_at(1, base);
        gate.mark_skipped_at(99, base + Duration::from_secs(31));
        assert!(!gate.take_skipped_at(1, base + Duration::from_secs(31)));
        assert!(
            gate.take_skipped_at(10, base + Duration::from_secs(31)),
            "expired pruning must not evict a fresh marker via the cap"
        );
        assert!(gate.take_skipped_at(99, base + Duration::from_secs(31)));
    }

    #[test]
    fn bypass_requires_matching_hwnd_active_leader_and_no_webview_focus() {
        let hwnd = std::ptr::without_provenance_mut::<c_void>(1);
        let other = std::ptr::without_provenance_mut::<c_void>(2);
        let gate = LeaderImeGate::default();
        gate.bind(hwnd);
        let now = Instant::now();
        let active = Some(now + Duration::from_secs(1));
        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));
        gate.sync(active, false);
        assert!(gate.should_bypass(hwnd, WM_KEYDOWN, now));
        assert!(!gate.should_bypass(other, WM_KEYDOWN, now));
        assert!(!gate.should_bypass(hwnd, WM_KEYUP, now));
        gate.sync(active, true);
        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));
        gate.sync(None, false);
        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));
    }

    #[test]
    fn ending_leader_wait_clears_unconsumed_skipped_markers() {
        let now = Instant::now();
        let gate = LeaderImeGate::default();
        gate.sync(Some(now + Duration::from_secs(1)), false);
        // An AltGr pseudo-LCtrl keydown (0x1d) that Rune never delivers as a
        // physical press must not outlive the leader wait and affect a later press.
        gate.mark_skipped(0x1d);
        assert!(gate.skipped_pending());
        gate.sync(None, false);
        assert!(!gate.skipped_pending());
        assert!(!gate.take_skipped(0x1d));
    }
}
