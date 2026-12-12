use super::{PaneWebView, WebViewTarget};
use crate::host::socket_webview::SocketWebViews;
use crate::webview::{Placement, WebView};

/// WebView controllers, z-order, presented hit-test rects, focus/hover/capture
/// targets, and startup error state owned by `Host`.
#[derive(Default)]
pub(in crate::host) struct WebViewState {
    // Controllers must drop before the host's renderer and composition target.
    pub(in crate::host) configured: Option<PaneWebView>,
    pub(in crate::host) socket: SocketWebViews,
    order: Vec<WebViewTarget>,
    presented: Vec<(WebViewTarget, Placement)>,
    focus: Option<WebViewTarget>,
    hover: Option<WebViewTarget>,
    capture: Option<WebViewTarget>,
    error: Option<String>,
}

impl WebViewState {
    pub(in crate::host) fn pane_webview<'a>(
        &'a self,
        target: &WebViewTarget,
        form: Option<&'a PaneWebView>,
    ) -> Option<&'a PaneWebView> {
        match target {
            WebViewTarget::Configured => self.configured.as_ref(),
            WebViewTarget::Form => form,
            WebViewTarget::Socket(id) => self.socket.instances.get(id).map(|web| &web.pane),
        }
    }

    pub(in crate::host) fn pane_webview_mut<'a>(
        &'a mut self,
        target: &WebViewTarget,
        form: Option<&'a mut PaneWebView>,
    ) -> Option<&'a mut PaneWebView> {
        match target {
            WebViewTarget::Configured => self.configured.as_mut(),
            WebViewTarget::Form => form,
            WebViewTarget::Socket(id) => self.socket.instances.get_mut(id).map(|web| &mut web.pane),
        }
    }

    pub(in crate::host) fn socket_controllers(&self) -> impl Iterator<Item = WebViewTarget> + '_ {
        self.socket
            .instances
            .iter()
            .filter(|(_, web)| web.pane.view.is_some())
            .map(|(id, _)| WebViewTarget::Socket(id.clone()))
    }

    pub(in crate::host) fn error(&self) -> Option<&String> {
        self.error.as_ref()
    }

    pub(in crate::host) fn set_error(&mut self, message: String) {
        self.error = Some(message);
    }

    pub(in crate::host) fn clear_error(&mut self) -> bool {
        self.error.take().is_some()
    }

    pub(in crate::host) fn clear_configured(&mut self) {
        self.configured = None;
        self.error = None;
    }

    pub(in crate::host) fn focus(&self) -> Option<&WebViewTarget> {
        self.focus.as_ref()
    }

    pub(in crate::host) fn has_focus(&self) -> bool {
        self.focus.is_some()
    }

    pub(in crate::host) fn is_focused(&self, target: &WebViewTarget) -> bool {
        self.focus.as_ref() == Some(target)
    }

    /// Replaces the focused target if it changed, returning `Some(previous)` on
    /// transition or `None` when the target was already active.
    pub(in crate::host) fn replace_focus(
        &mut self,
        target: Option<&WebViewTarget>,
    ) -> Option<Option<WebViewTarget>> {
        if self.focus.as_ref() == target {
            return None;
        }
        let previous = self.focus.take();
        self.focus = target.cloned();
        Some(previous)
    }

    pub(in crate::host) fn hover(&self) -> Option<&WebViewTarget> {
        self.hover.as_ref()
    }

    pub(in crate::host) fn set_hover(&mut self, target: Option<WebViewTarget>) {
        self.hover = target;
    }

    pub(in crate::host) fn take_hover(&mut self) -> Option<WebViewTarget> {
        self.hover.take()
    }

    pub(in crate::host) fn clear_hover_if(&mut self, target: &WebViewTarget) -> bool {
        if self.hover.as_ref() == Some(target) {
            self.hover = None;
            true
        } else {
            false
        }
    }

    pub(in crate::host) fn capture(&self) -> Option<&WebViewTarget> {
        self.capture.as_ref()
    }

    pub(in crate::host) fn has_capture(&self) -> bool {
        self.capture.is_some()
    }

    pub(in crate::host) fn is_captured(&self, target: &WebViewTarget) -> bool {
        self.capture.as_ref() == Some(target)
    }

    pub(in crate::host) fn set_capture(&mut self, target: Option<WebViewTarget>) {
        self.capture = target;
    }

    pub(in crate::host) fn clear_capture_if(&mut self, target: &WebViewTarget) -> bool {
        if self.capture.as_ref() == Some(target) {
            self.capture = None;
            true
        } else {
            false
        }
    }

    pub(in crate::host) fn order(&self) -> &[WebViewTarget] {
        &self.order
    }

    pub(in crate::host) fn has_ordered(&self) -> bool {
        !self.order.is_empty()
    }

    pub(in crate::host) fn set_order(&mut self, order: Vec<WebViewTarget>) {
        self.order = order;
    }

    pub(in crate::host) fn remove_from_order(&mut self, target: &WebViewTarget) {
        self.order.retain(|current| current != target);
    }

    pub(in crate::host) fn presented(&self) -> &[(WebViewTarget, Placement)] {
        &self.presented
    }

    pub(in crate::host) fn presented_placement(&self, target: &WebViewTarget) -> Option<Placement> {
        self.presented
            .iter()
            .find(|(id, _)| id == target)
            .map(|(_, rect)| *rect)
    }

    pub(in crate::host) fn remove_from_presented(&mut self, target: &WebViewTarget) {
        self.presented.retain(|(id, _)| id != target);
    }

    pub(in crate::host) fn publish_presented(&mut self, form: Option<&PaneWebView>) {
        self.presented.clear();
        for target in &self.order {
            let web = match target {
                WebViewTarget::Configured => self.configured.as_ref(),
                WebViewTarget::Form => form,
                WebViewTarget::Socket(id) => self.socket.instances.get(id).map(|web| &web.pane),
            };
            if let Some(rect) = web
                .and_then(|web| web.view.as_ref())
                .and_then(WebView::placement)
            {
                self.presented.push((target.clone(), rect));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_session::FIRST_PANE_ID;
    use std::rc::Rc;
    use windows::Win32::Foundation::RECT;

    fn sample_placement(right: i32) -> Placement {
        Placement {
            bounds: RECT {
                left: 0,
                top: 0,
                right,
                bottom: 100,
            },
            clip: RECT {
                left: 0,
                top: 0,
                right,
                bottom: 100,
            },
        }
    }

    #[test]
    fn replace_focus_tracks_transitions_and_ignores_noops() {
        let mut state = WebViewState::default();
        let configured = WebViewTarget::Configured;
        let socket = WebViewTarget::Socket(Rc::from("pane-1"));

        assert!(!state.has_focus());
        assert_eq!(state.replace_focus(None), None);

        assert_eq!(state.replace_focus(Some(&configured)), Some(None));
        assert!(state.has_focus());
        assert!(state.is_focused(&configured));
        assert_eq!(state.replace_focus(Some(&configured)), None);

        assert_eq!(
            state.replace_focus(Some(&socket)),
            Some(Some(configured.clone()))
        );
        assert!(state.is_focused(&socket));
        assert!(!state.is_focused(&configured));

        assert_eq!(state.replace_focus(None), Some(Some(socket)));
        assert!(!state.has_focus());
    }

    #[test]
    fn capture_and_hover_clear_only_matching_targets() {
        let mut state = WebViewState::default();
        let configured = WebViewTarget::Configured;
        let form = WebViewTarget::Form;

        state.set_capture(Some(configured.clone()));
        state.set_hover(Some(configured.clone()));

        assert!(state.has_capture());
        assert!(state.is_captured(&configured));
        assert!(!state.clear_capture_if(&form));
        assert!(state.is_captured(&configured));
        assert!(state.clear_capture_if(&configured));
        assert!(!state.has_capture());

        assert!(!state.clear_hover_if(&form));
        assert_eq!(state.hover(), Some(&configured));
        assert!(state.clear_hover_if(&configured));
        assert_eq!(state.hover(), None);

        state.set_hover(Some(form.clone()));
        assert_eq!(state.take_hover(), Some(form));
        assert_eq!(state.hover(), None);
    }

    #[test]
    fn order_presented_and_error_lifecycle() {
        let mut state = WebViewState::default();
        let configured = WebViewTarget::Configured;
        let form = WebViewTarget::Form;
        let socket = WebViewTarget::Socket(Rc::from("s1"));

        assert!(!state.has_ordered());
        state.set_order(vec![configured.clone(), form.clone(), socket.clone()]);
        assert!(state.has_ordered());
        state.remove_from_order(&form);
        assert_eq!(state.order(), &[configured.clone(), socket.clone()]);

        let rect_a = sample_placement(200);
        let rect_b = sample_placement(400);
        state.presented = vec![(configured.clone(), rect_a), (socket.clone(), rect_b)];
        assert_eq!(state.presented_placement(&configured), Some(rect_a));
        assert_eq!(state.presented_placement(&form), None);
        state.remove_from_presented(&configured);
        assert_eq!(state.presented_placement(&configured), None);
        assert_eq!(state.presented_placement(&socket), Some(rect_b));

        state.configured = Some(PaneWebView::new(FIRST_PANE_ID));
        state.set_error("boom".into());
        assert_eq!(state.error().map(String::as_str), Some("boom"));
        assert!(state.clear_error());
        assert!(!state.clear_error());

        state.set_error("again".into());
        state.clear_configured();
        assert!(state.configured.is_none());
        assert!(state.error().is_none());
    }
}
