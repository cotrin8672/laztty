use super::{DRAG_INTERVAL, Host};
use crate::{
    input_state::take_due,
    window_state::{min_common_deadline, tick_common_timers},
};
use std::time::Instant;

impl Host {
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let common = min_common_deadline(
            now,
            self.frame_interval(),
            &self.chrome,
            &self.blink,
            self.shortcuts.borrow().leader_deadline,
            self.split_transition.as_ref(),
            &self.renderer,
        );
        [
            self.config_deadline,
            self.web_assets_deadline,
            self.form_anchor_deadline(),
            self.search_deadline,
            self.image_deadline,
            self.drag_deadline,
            self.wheel_deadline(),
            common,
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
        let hwnd = self.hwnd;
        let common_due = tick_common_timers(
            now,
            &mut self.chrome,
            &mut self.blink,
            &mut self.shortcuts.borrow_mut().leader_deadline,
            &mut self.split_transition,
            &mut self.renderer,
            || crate::chrome::cursor_in_client(hwnd),
        );
        if common_due || search_due || image_due || wheel_due {
            self.invalidate();
        }
        if take_due(&mut self.drag_deadline, now) && self.dragging && self.drag_scroll != 0 {
            self.session.scroll(self.drag_scroll);
            self.extend_drag();
            self.drag_deadline = Some(now + DRAG_INTERVAL);
        }
    }
}
