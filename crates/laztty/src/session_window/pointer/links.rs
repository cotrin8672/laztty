use super::{AttachedWindow, hwnd};
use crate::{
    session_window::scene::Pane,
    session_wire::{LinkPoint, LinkResult},
};
use laztty_terminal_api::{Frame, Modifiers, SelectionGesture};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Links {
    requested: Option<LinkPoint>,
    shown: Option<LinkResult>,
    pressed: Option<LinkPoint>,
    clicked: Option<(LinkPoint, Instant)>,
}

impl Links {
    pub(super) fn cancel_click(&mut self) {
        self.pressed = None;
        self.clicked = None;
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn active(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|hover| hover.link.is_some())
    }
    fn may_query(&self, mouse_reporting: bool, mods: Modifiers) -> bool {
        // Shift already routes a left click to the terminal instead of the application.
        // Let a click started that way finish even if Shift is released before the reply.
        !mouse_reporting
            || (mods.shift && !mods.ctrl && !mods.alt)
            || self.pressed.is_some()
            || self.clicked.is_some()
    }

    fn ready(&mut self, current: Option<LinkPoint>) -> Option<&str> {
        self.ready_at(current, Instant::now())
    }

    fn ready_at(&mut self, current: Option<LinkPoint>, now: Instant) -> Option<&str> {
        let (click, when) = self.clicked?;
        let result = self.shown.as_ref()?;
        self.clicked = None;
        if result.point != click
            || current != Some(click)
            || now.duration_since(when) > Duration::from_secs(1)
        {
            return None;
        }
        let (url, _) = result.link.as_ref()?;
        laztty_terminal_api::link_address(url).then_some(url.as_str())
    }
}

impl super::Pointer {
    pub(super) fn finish_link_selection(&mut self, current: Option<LinkPoint>) {
        // End selection without discarding a click still waiting for the server.
        self.selection = None;
        self.links.clicked = self
            .links
            .pressed
            .take()
            .filter(|&start| Some(start) == current)
            .map(|start| (start, Instant::now()));
    }
}

impl AttachedWindow {
    pub(super) fn clear_link(&mut self) {
        let hovered = self.pointer.links.active();
        self.pointer.links.clear();
        if hovered {
            self.window.request_redraw();
            self.chrome_cursor();
        }
    }

    pub(super) fn link_point(&self) -> Option<LinkPoint> {
        if self.modal.is_active() {
            return None;
        }
        let position = self.pointer.position?;
        if self.surface_target(position).is_some() {
            return None;
        }
        let hit = self.hit(None)?;
        if !self
            .pointer
            .links
            .may_query(hit.modes.mouse_reporting, self.keys.mods)
        {
            return None;
        }
        let point = self.pointer.selection_hit(hit, SelectionGesture::Start)?;
        let preceding = self
            .scene
            .as_ref()?
            .pane(hit.pane)?
            .frame
            .preceding
            .is_some();
        Some(LinkPoint {
            pane: hit.pane,
            col: point.col,
            row: point.row,
            offset: point.scroll_offset,
            revision: point.screen_revision,
            preceding,
        })
    }

    pub(in crate::session_window) fn update_link(&mut self) {
        let point = self.link_point();
        let state = &mut self.pointer.links;
        if state.pressed.is_some_and(|start| Some(start) != point)
            || state.clicked.is_some_and(|(click, _)| Some(click) != point)
        {
            state.cancel_click();
        }
        if state.shown.as_ref().map(|hover| hover.point) == point {
            return;
        }
        if state.active() {
            self.window.request_redraw();
        }
        state.shown = None;
        // Keep at most one outstanding query even during a fast pointer sweep.
        if state.requested.is_none()
            && let Some(point) = point
            && self.client.link_at(point)
        {
            state.requested = Some(point);
        }
        self.chrome_cursor();
    }

    pub(super) fn press_link(&mut self, plain: bool) {
        self.pointer.links.clicked = None;
        self.update_link();
        self.pointer.links.pressed = plain.then(|| self.link_point()).flatten();
    }

    pub(super) fn open_clicked_link(&mut self) {
        let point = self.link_point();
        if !self.window.has_focus() {
            self.pointer.links.cancel_click();
            return;
        }
        let Some(pane) = point.map(|p| p.pane) else {
            return;
        };
        let Some(url) = self.pointer.links.ready(point).map(str::to_owned) else {
            return;
        };
        let path = laztty_terminal_api::file_link_path(&url);
        if path.is_some() && !self.local_file_links() {
            return;
        }
        // Never inspect a path just to hover. Keep checked components pinned
        // during dispatch, so a local junction cannot redirect the path.
        let _files = if let Some(path) = &path {
            match crate::host::win32::pin_link_document(path) {
                Ok(files) => files,
                Err(error) => {
                    self.show_notice(format!("Cannot open file link: {error:#}"));
                    return;
                }
            }
        } else {
            Vec::new()
        };
        let decision = self
            .options
            .shell_handlers
            .open_link(&url, path.as_deref(), pane);
        self.run_script_pending(Some(pane));
        match decision {
            Ok(true) => {
                if let Ok(handle) = hwnd(&self.window) {
                    crate::host::win32::open_link(handle, path.as_deref().unwrap_or(&url));
                }
            }
            Ok(false) => {}
            Err(error) => self.show_notice(format!("TypeScript openLink: {error:#}")),
        }
    }

    fn local_file_links(&self) -> bool {
        self.client.local_paste
            && self
                .client
                .local
                .as_ref()
                .is_some_and(|local| local.is_logon())
    }

    pub(in crate::session_window) fn receive_link(&mut self) {
        let Some(mut result) = self.client.take_link() else {
            return;
        };
        if self.pointer.links.requested != Some(result.point) {
            return;
        }
        self.pointer.links.requested = None;
        if result.link.as_ref().is_some_and(|(url, _)| {
            !laztty_terminal_api::web_address(url)
                && (!self.local_file_links() || laztty_terminal_api::file_link_path(url).is_none())
        }) {
            result.link = None;
        }
        if Some(result.point) == self.link_point() {
            self.pointer.links.shown = Some(result);
            self.open_clicked_link();
            self.chrome_cursor();
            self.window.request_redraw();
        } else {
            self.update_link();
        }
    }

    pub(in crate::session_window) fn paint_link(&self, pane: &Pane, frame: &mut Frame) {
        if let Some(LinkResult {
            point,
            link: Some((_, cells)),
        }) = &self.pointer.links.shown
            && point.pane == pane.placement.id
            && Some(point.revision) == pane.screen_revision
            && point.offset as usize == frame.scroll_offset
            && point.preceding == frame.preceding.is_some()
        {
            laztty_terminal_api::underline_link(frame, cells.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point() -> LinkPoint {
        LinkPoint {
            pane: 7,
            col: 1,
            row: -1,
            offset: 8,
            revision: 9,
            preceding: true,
        }
    }

    fn response(url: &str) -> LinkResult {
        LinkResult {
            point: point(),
            link: Some((url.into(), 0..=4)),
        }
    }

    proptest::proptest! {
        #[test]
        fn link_actions_follow_gesture_and_reply_order(ops in proptest::collection::vec(0u8..9,1..48)) {
            let mut pointer = super::super::Pointer::default();
            let url = "https://example.org/";
            let mut current = point();
            let mut pressed = None;
            let mut waiting = None;
            let mut shown = None;
            for op in ops {
                match op {
                    0 => {
                        pointer.links.cancel_click();
                        pointer.links.pressed = Some(current);
                        pressed = Some(current);
                        waiting = None;
                    }
                    1 => {
                        pointer.finish_link_selection(Some(current));
                        waiting = pressed.take().filter(|start| *start == current);
                    }
                    2 | 3 => {
                        let mut reply = response(url);
                        reply.point = current;
                        if op == 3 {reply.point.revision += 1;}
                        shown = Some(reply.point);
                        pointer.links.shown = Some(reply);
                    }
                    4 => {
                        pointer.links.cancel_click();
                        pressed = None;
                        waiting = None;
                    }
                    5 => {
                        pointer.links.clear();
                        pressed = None;
                        waiting = None;
                        shown = None;
                    }
                    6 => current.pane ^= 1,
                    7 => current.offset ^= 1,
                    _ => {}
                }
                // No response leaves a click queued. A response consumes it even
                // on mismatch. Probe again to catch duplicate launches.
                let elapsed = if op == 8 {1001} else {1000};
                let now = pointer.links.clicked.map_or_else(Instant::now, |(_, t)| t + Duration::from_millis(elapsed));
                let open = shown.is_some() && waiting.take() == Some(current)
                    && shown == Some(current) && elapsed <= 1000;
                proptest::prop_assert_eq!(pointer.links.ready_at(Some(current),now),open.then_some(url));
                proptest::prop_assert_eq!(pointer.links.ready_at(Some(current),now),None);
            }
        }
    }

    #[test]
    fn hover_never_launches_and_the_click_is_consumed_once() {
        let url = "https://example.org/";
        let mut state = Links {
            shown: Some(response(url)),
            ..Default::default()
        };
        assert_eq!(state.ready(Some(point())), None);
        state.clicked = Some((point(), Instant::now()));
        assert_eq!(state.ready(Some(point())), Some(url));
        assert_eq!(state.ready(Some(point())), None);
    }

    #[test]
    fn document_click_is_consumed_once_like_web_clicks() {
        let url = "file:///C:/report.pdf";
        let mut state = Links {
            shown: Some(response(url)),
            ..Default::default()
        };
        assert_eq!(state.ready(Some(point())), None);
        state.clicked = Some((point(), Instant::now()));
        assert_eq!(state.ready(Some(point())), Some(url));
        assert_eq!(state.ready(Some(point())), None);
    }

    #[test]
    fn quick_release_waits_for_the_matching_reply_and_opens_only_once() {
        let mut pointer = super::super::Pointer::default();
        pointer.links.pressed = Some(point());
        pointer.finish_link_selection(Some(point()));
        assert_eq!(pointer.links.ready(Some(point())), None); // no reply yet
        pointer.links.shown = Some(response("https://example.org/"));
        assert_eq!(
            pointer.links.ready(Some(point())),
            Some("https://example.org/")
        );
        assert_eq!(pointer.links.ready(Some(point())), None);
        pointer.links.pressed = Some(point());
        pointer.finish_link_selection(None); // released outside the original cell
        assert_eq!(pointer.links.ready(Some(point())), None);
    }

    #[test]
    fn application_mouse_mode_only_allows_the_terminal_override_or_an_existing_click() {
        let mut links = Links::default();
        let plain = Modifiers::default();
        assert!(links.may_query(false, plain));
        assert!(!links.may_query(true, plain));
        assert!(links.may_query(
            true,
            Modifiers {
                shift: true,
                ..plain
            }
        ));
        assert!(!links.may_query(
            true,
            Modifiers {
                shift: true,
                alt: true,
                ..plain
            }
        ));
        assert!(!links.may_query(
            true,
            Modifiers {
                shift: true,
                ctrl: true,
                ..plain
            }
        ));
        links.clicked = Some((point(), Instant::now()));
        assert!(links.may_query(true, plain));
        links.cancel_click();
        assert!(!links.may_query(true, plain));
    }

    #[test]
    fn drag_and_wheel_cancel_even_a_delayed_link_response() {
        let mut state = Links {
            pressed: Some(point()),
            clicked: Some((point(), Instant::now())),
            requested: Some(point()),
            ..Default::default()
        };
        state.cancel_click();
        assert!(state.pressed.is_none());
        state.shown = Some(response("https://example.org/"));
        assert_eq!(state.ready(Some(point())), None);
        state.clear();
        assert!(state.requested.is_none());
        assert!(!state.active());
    }

    #[test]
    fn link_requires_the_same_viewport_and_a_safe_web_address() {
        for next in [
            None,
            Some(LinkPoint {
                offset: 9,
                ..point()
            }),
            Some(LinkPoint {
                revision: 10,
                ..point()
            }),
            Some(LinkPoint { pane: 2, ..point() }),
        ] {
            let mut state = Links {
                shown: Some(response("https://example.org/")),
                clicked: Some((point(), Instant::now())),
                ..Default::default()
            };
            assert_eq!(state.ready(next), None);
            assert_eq!(state.ready(Some(point())), None);
        }
        let mut state = Links {
            shown: Some(response("file:///C:/not-a-web-page")),
            clicked: Some((point(), Instant::now())),
            ..Default::default()
        };
        assert_eq!(state.ready(Some(point())), None);
    }
}
