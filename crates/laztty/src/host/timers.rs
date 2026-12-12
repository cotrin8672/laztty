use super::Host;
use crate::{
    input_state::{Blink, take_due},
    window_state::{min_common_deadline, tick_common_timers},
};
use std::time::{Duration, Instant};

const CONFIG_DELAY: Duration = Duration::from_millis(150);
const WEB_ASSETS_DELAY: Duration = Duration::from_millis(150);
const DRAG_INTERVAL: Duration = Duration::from_millis(50);
const SEARCH_DELAY: Duration = Duration::from_millis(100);
const FORM_ANCHOR_TIMEOUT: Duration = Duration::from_secs(5);

/// Scheduled host deadlines and cursor blink timing.
#[derive(Default)]
pub(super) struct Timers {
    config: Option<Instant>,
    web_assets: Option<Instant>,
    search: Option<Instant>,
    image: Option<Instant>,
    drag: Option<Instant>,
    form_anchor: Option<Instant>,
    wheel: Option<Instant>,
    pub(super) blink: Blink,
}

impl Timers {
    pub(super) fn arm_config(&mut self, now: Instant) {
        self.config = Some(now + CONFIG_DELAY);
    }

    pub(super) fn arm_web_assets(&mut self, now: Instant) {
        self.web_assets = Some(now + WEB_ASSETS_DELAY);
    }

    pub(super) fn clear_web_assets(&mut self) {
        self.web_assets = None;
    }

    pub(super) fn arm_search(&mut self, now: Instant) {
        self.search = Some(now + SEARCH_DELAY);
    }

    pub(super) fn set_image(&mut self, deadline: Option<Instant>) {
        self.image = deadline;
    }

    pub(super) fn clear_image(&mut self) {
        self.image = None;
    }

    pub(super) fn arm_drag(&mut self, now: Instant) {
        self.drag = Some(now + DRAG_INTERVAL);
    }

    pub(super) fn clear_drag(&mut self) {
        self.drag = None;
    }

    pub(super) fn arm_form_anchor(&mut self, now: Instant) {
        self.form_anchor = Some(now + FORM_ANCHOR_TIMEOUT);
    }

    pub(super) fn clear_form_anchor(&mut self) {
        self.form_anchor = None;
    }

    pub(super) fn is_form_anchor_due(&self, now: Instant) -> bool {
        self.form_anchor.is_some_and(|deadline| deadline <= now)
    }

    pub(super) fn set_wheel(&mut self, deadline: Option<Instant>) {
        self.wheel = deadline;
    }

    pub(super) fn clear_wheel(&mut self) {
        self.wheel = None;
    }

    pub(super) fn reset_for_pane_switch(&mut self) {
        self.search = None;
        self.image = None;
        self.blink.stop();
    }

    pub(super) fn next_deadline(
        &self,
        extra: impl IntoIterator<Item = Option<Instant>>,
    ) -> Option<Instant> {
        [
            self.config,
            self.web_assets,
            self.search,
            self.image,
            self.drag,
            self.form_anchor,
            self.wheel,
        ]
        .into_iter()
        .chain(extra)
        .flatten()
        .min()
    }

    pub(super) fn take_config_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.config, now)
    }

    pub(super) fn take_web_assets_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.web_assets, now)
    }

    pub(super) fn take_search_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.search, now)
    }

    pub(super) fn take_image_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.image, now)
    }

    pub(super) fn take_drag_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.drag, now)
    }

    pub(super) fn take_wheel_due(&mut self, now: Instant) -> bool {
        take_due(&mut self.wheel, now)
    }
}

impl Host {
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let common = min_common_deadline(
            now,
            self.frame_interval(),
            &self.chrome,
            &self.timers.blink,
            self.shortcuts.borrow().leader_deadline,
            self.split_transition.as_ref(),
            &self.renderer,
        );
        self.timers.next_deadline([common])
    }

    pub(super) fn run_due_timers(&mut self, now: Instant) {
        if self.timers.take_config_due(now) {
            self.reload(false);
        }
        if self.timers.take_web_assets_due(now) {
            self.reload_webview();
        }
        if self.timers.is_form_anchor_due(now) {
            self.advance_form_anchor(now);
        }
        let search_due = self.timers.take_search_due(now);
        let image_due = self.timers.take_image_due(now);
        let wheel_due = self.wheel_due(now);
        let hwnd = self.hwnd;
        let common_due = tick_common_timers(
            now,
            &mut self.chrome,
            &mut self.timers.blink,
            &mut self.shortcuts.borrow_mut().leader_deadline,
            &mut self.split_transition,
            &mut self.renderer,
            || crate::chrome::cursor_in_client(hwnd),
        );
        if common_due || search_due || image_due || wheel_due {
            self.invalidate();
        }
        if self.timers.take_drag_due(now)
            && self.pointer.is_dragging()
            && self.pointer.drag_scroll() != 0
        {
            self.session.scroll(self.pointer.drag_scroll());
            self.extend_drag();
            self.timers.arm_drag(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_deadline_picks_earliest_active_timer_and_external_deadline() {
        let now = Instant::now();
        let mut timers = Timers::default();
        assert_eq!(timers.next_deadline([]), None);

        timers.arm_form_anchor(now);
        assert_eq!(timers.next_deadline([]), Some(now + FORM_ANCHOR_TIMEOUT));

        timers.arm_config(now);
        timers.arm_search(now);
        assert_eq!(timers.next_deadline([]), Some(now + SEARCH_DELAY));

        timers.arm_drag(now);
        assert_eq!(timers.next_deadline([]), Some(now + DRAG_INTERVAL));

        let wheel = now + Duration::from_millis(25);
        timers.set_wheel(Some(wheel));
        assert_eq!(timers.next_deadline([]), Some(wheel));

        let external = now + Duration::from_millis(10);
        assert_eq!(timers.next_deadline([Some(external)]), Some(external));
    }

    #[test]
    fn take_due_fires_once_at_or_after_deadline() {
        let now = Instant::now();
        let mut timers = Timers::default();
        timers.arm_config(now);
        timers.arm_web_assets(now);
        timers.arm_search(now);
        timers.set_image(Some(now + Duration::from_millis(75)));
        timers.arm_drag(now);
        timers.set_wheel(Some(now + Duration::from_millis(30)));
        timers.arm_form_anchor(now);

        assert!(!timers.take_wheel_due(now + Duration::from_millis(29)));
        assert!(timers.take_wheel_due(now + Duration::from_millis(30)));
        assert!(!timers.take_wheel_due(now + Duration::from_millis(30)));

        assert!(!timers.take_drag_due(now + Duration::from_millis(49)));
        assert!(timers.take_drag_due(now + DRAG_INTERVAL));
        assert!(!timers.take_drag_due(now + DRAG_INTERVAL));

        assert!(timers.take_image_due(now + Duration::from_millis(75)));
        assert!(!timers.take_image_due(now + Duration::from_millis(75)));

        assert!(timers.take_search_due(now + SEARCH_DELAY));
        assert!(timers.take_config_due(now + CONFIG_DELAY));
        assert!(timers.take_web_assets_due(now + WEB_ASSETS_DELAY));

        assert!(!timers.is_form_anchor_due(now + FORM_ANCHOR_TIMEOUT - Duration::from_millis(1)));
        assert!(timers.is_form_anchor_due(now + FORM_ANCHOR_TIMEOUT));
        timers.clear_form_anchor();
        assert!(!timers.is_form_anchor_due(now + FORM_ANCHOR_TIMEOUT));
        assert_eq!(timers.next_deadline([]), None);
    }

    #[test]
    fn clear_and_pane_switch_reset_expected_deadlines() {
        let now = Instant::now();
        let mut timers = Timers::default();
        timers.arm_config(now);
        timers.arm_web_assets(now);
        timers.arm_search(now);
        timers.set_image(Some(now + Duration::from_millis(20)));
        timers.arm_drag(now);
        timers.set_wheel(Some(now + Duration::from_millis(15)));
        timers.arm_form_anchor(now);

        timers.clear_web_assets();
        timers.clear_drag();
        timers.clear_wheel();
        timers.clear_form_anchor();
        timers.reset_for_pane_switch();

        assert_eq!(timers.next_deadline([]), Some(now + CONFIG_DELAY));
    }
}
