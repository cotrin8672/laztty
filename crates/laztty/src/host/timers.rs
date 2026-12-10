use super::{DRAG_INTERVAL, Host};
use crate::input_state::take_due;
use std::time::Instant;

impl Host {
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        [
            self.config_deadline,
            self.web_assets_deadline,
            self.form_anchor_deadline(),
            self.search_deadline,
            self.image_deadline,
            self.drag_deadline,
            self.blink.next_deadline(),
            self.shortcuts.borrow().leader_deadline,
            self.wheel_deadline(),
            self.renderer.cursor_animation_deadline(),
            self.split_transition
                .as_ref()
                .and_then(|motion| motion.deadline),
            self.chrome.deadline(Instant::now(), self.frame_interval()),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn run_due_timers(&mut self, now: Instant) {
        if take_due(&mut self.config_deadline, now) {
            self.reload(false);
        }
        if take_due(&mut self.web_assets_deadline, now) {
            self.reload_webview();
        }
        if self
            .form_anchor_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.advance_form_anchor(now);
        }
        let search_due = take_due(&mut self.search_deadline, now);
        let image_due = take_due(&mut self.image_deadline, now);
        let wheel_due = self.wheel_due(now);
        let cursor_due = self.renderer.cursor_animation_due(now);
        let split_due = self
            .split_transition
            .as_mut()
            .is_some_and(|motion| take_due(&mut motion.deadline, now));
        let blink_changed = self.blink.tick(now);
        let leader_expired = self.shortcuts.borrow_mut().expire_leader(now);
        let hwnd = self.hwnd;
        let chrome_due = self
            .chrome
            .tick(now, || crate::chrome::cursor_in_client(hwnd));
        if chrome_due
            || search_due
            || image_due
            || wheel_due
            || blink_changed
            || cursor_due
            || split_due
            || leader_expired
        {
            self.invalidate();
        }
        if take_due(&mut self.drag_deadline, now) && self.dragging && self.drag_scroll != 0 {
            self.session.scroll(self.drag_scroll);
            self.extend_drag();
            self.drag_deadline = Some(now + DRAG_INTERVAL);
        }
    }
}
