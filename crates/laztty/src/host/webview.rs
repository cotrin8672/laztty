mod focus;
mod input;
mod placement;

use super::{Host, ShortcutState, Wake};
use crate::{
    config::Action,
    watch::PathWatcher,
    webview::{Page, WebView},
};
use anyhow::Result;
use laztty_core::MouseButton;
use laztty_session::PaneId;
use laztty_surface::CellSize;
use std::rc::Rc;

#[cfg(test)]
use crate::webview::Placement;
#[cfg(test)]
use input::*;
#[cfg(test)]
use laztty_render::GridPlacement;
#[cfg(test)]
use laztty_session::{PanePlacement, PaneRect};
#[cfg(test)]
use placement::*;
#[cfg(test)]
use windows::Win32::Foundation::RECT;
#[cfg(test)]
use windows_sys::Win32::Foundation::POINT;
#[cfg(test)]
use winit::event::MouseScrollDelta;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WebViewTarget {
    Configured,
    Form,
    Socket(Rc<str>),
}

pub(super) struct PaneWebView {
    pub(super) owner: PaneId,
    pub(super) interactive: bool,
    assets: Option<PathWatcher>,
    pub(super) view: Option<WebView>,
    buttons: u32,
}

impl PaneWebView {
    pub(super) fn new(owner: PaneId) -> Self {
        Self {
            owner,
            interactive: true,
            assets: None,
            view: None,
            buttons: 0,
        }
    }

    pub(self) fn cancel_buttons(&mut self) -> Result<()> {
        let mut buttons = std::mem::take(&mut self.buttons);
        if let Some(view) = &self.view {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, up) = input::button_message(button);
                if buttons & mask != 0 {
                    buttons &= !mask;
                    // End the drag outside the viewport to avoid a click on capture loss.
                    view.mouse(up, buttons, 0, -1, -1)?;
                }
            }
        }
        Ok(())
    }
}

pub(super) struct WebViewCells {
    target: WebViewTarget,
    owner: PaneId,
    origin: (i32, i32),
    displacement: u32,
    size: CellSize,
}

impl Host {
    pub(self) fn pane_webview(&self, target: &WebViewTarget) -> Option<&PaneWebView> {
        match target {
            WebViewTarget::Configured => self.webview.as_ref(),
            WebViewTarget::Form => self.cli_form.as_ref().map(|form| &form.pane),
            WebViewTarget::Socket(id) => {
                self.socket_webviews.instances.get(id).map(|web| &web.pane)
            }
        }
    }

    pub(self) fn pane_webview_mut(&mut self, target: &WebViewTarget) -> Option<&mut PaneWebView> {
        match target {
            WebViewTarget::Configured => self.webview.as_mut(),
            WebViewTarget::Form => self.cli_form.as_mut().map(|form| &mut form.pane),
            WebViewTarget::Socket(id) => self
                .socket_webviews
                .instances
                .get_mut(id)
                .map(|web| &mut web.pane),
        }
    }

    pub(super) fn webview_for(&self, target: &WebViewTarget) -> Option<&WebView> {
        self.pane_webview(target)?.view.as_ref()
    }

    pub(super) fn configure_webview(&mut self) {
        self.forget_webview(&WebViewTarget::Configured);
        self.webview = None;
        self.webview_error = None;
        self.timers.clear_web_assets();
        let Some(config) = &self.options.webview else {
            return;
        };
        let proxy = self.output_proxy.clone();
        let assets = PathWatcher::web_assets(&config.html, move || {
            let _ = proxy.send_event(Wake::WebAssetsChanged);
        })
        .map_err(|error| tracing::warn!("watch WebView2 assets: {error:#}"))
        .ok();
        self.webview = Some(PaneWebView {
            assets,
            ..PaneWebView::new(self.session.active_id())
        });
        self.load_webview();
    }

    pub(super) fn reload_webview(&mut self) {
        if let Some(watcher) = self.webview.as_mut().and_then(|web| web.assets.as_mut())
            && let Err(error) = watcher.refresh()
        {
            tracing::warn!("watch WebView2 assets: {error:#}");
        }
        self.load_webview();
    }

    fn load_webview(&mut self) {
        let (Some(web), Some(config)) = (&mut self.webview, &self.options.webview) else {
            return;
        };
        let result = (|| -> Result<()> {
            if let Some(view) = &mut web.view {
                return view.reload();
            }
            let page = Page::new(&config.html)?;
            let overlay = self.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            let view = WebView::start(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?;
            ShortcutState::bind_webview(&self.shortcuts, &view);
            web.view = Some(view);
            Ok(())
        })();
        if let Err(error) = result {
            self.webview_failed(&WebViewTarget::Configured, error);
            return;
        }
        if self.webview_error.take().is_some() {
            self.invalidate();
        }
        self.place_webview((self.size.0, self.size.1));
    }

    fn socket_controllers(&self) -> impl Iterator<Item = WebViewTarget> + '_ {
        self.socket_webviews
            .instances
            .iter()
            .filter(|(_, web)| web.pane.view.is_some())
            .map(|(id, _)| WebViewTarget::Socket(id.clone()))
    }

    pub(super) fn poll_webview(&mut self) -> Result<()> {
        self.poll_webview_target(&WebViewTarget::Form)?;
        let targets: Vec<_> = std::iter::once(WebViewTarget::Configured)
            .chain(self.socket_controllers())
            .collect();
        for target in targets {
            if self.exit {
                return Ok(());
            }
            self.poll_webview_target(&target)?;
        }
        if !self.exit {
            self.apply_socket_focus();
        }
        Ok(())
    }

    fn poll_webview_target(&mut self, target: &WebViewTarget) -> Result<()> {
        let Some(view) = self
            .pane_webview_mut(target)
            .and_then(|web| web.view.as_mut())
        else {
            return Ok(());
        };
        let placement = view.placement();
        let events = match view.poll() {
            Ok(events) => events,
            Err(error) => {
                self.webview_failed(target, error);
                return Ok(());
            }
        };
        let submission = match target {
            WebViewTarget::Form => view.pop_submission(),
            _ => None,
        };
        let shortcuts = view.take_shortcuts();
        if placement != view.placement() {
            self.invalidate();
        }
        self.update_webview_focus(target, events);
        if let WebViewTarget::Socket(id) = target {
            self.poll_socket_page(id);
        }
        self.run_webview_shortcuts(target, shortcuts)?;
        if let Some(result) = submission {
            self.submit_cli_form(result);
        }
        Ok(())
    }

    fn run_webview_shortcuts(
        &mut self,
        target: &WebViewTarget,
        shortcuts: Vec<(Action, u16, bool)>,
    ) -> Result<()> {
        let changed = !shortcuts.is_empty();
        for (action, _, _) in shortcuts {
            // An earlier shortcut in this batch can change the focus target.
            if self.exit || !self.webview_accepts_keyboard(target) {
                break;
            }
            self.perform(action)?;
        }
        if changed {
            self.refresh_webview_shortcuts();
        }
        Ok(())
    }

    pub(super) fn refresh_webview_shortcuts(&self) {
        let keys = self.shortcuts.borrow().printable_shortcuts();
        for target in &self.webview_order {
            if let Some(view) = self.webview_for(target) {
                view.set_modal_shortcuts(&keys);
            }
        }
    }

    pub(super) fn webview_parent_moved(&mut self) {
        let targets: Vec<_> = [WebViewTarget::Configured, WebViewTarget::Form]
            .into_iter()
            .chain(self.socket_controllers())
            .collect();
        for target in targets {
            if let Some(view) = self.webview_for(&target)
                && let Err(error) = view.parent_moved()
            {
                self.webview_failed(&target, error);
            }
        }
    }

    pub(super) fn forget_webview(&mut self, target: &WebViewTarget) {
        self.presented_webviews.retain(|(id, _)| id != target);
        self.clear_webview_focus(target);
        self.clear_webview_pointer(target);
        self.webview_order.retain(|current| current != target);
    }

    pub(self) fn webview_failed(&mut self, target: &WebViewTarget, error: anyhow::Error) {
        match target {
            WebViewTarget::Configured => {
                self.forget_webview(target);
                if let Some(web) = &mut self.webview {
                    web.view = None;
                    web.buttons = 0;
                }
                let message = format!("WebView2: {error:#}").replace(['\r', '\n'], " ");
                tracing::error!("{message}");
                self.webview_error = Some(message);
                self.invalidate();
            }
            WebViewTarget::Form => self.form_failed(error),
            WebViewTarget::Socket(id) => self.socket_webview_failed(id, error),
        }
    }
}

#[cfg(test)]
mod tests;
