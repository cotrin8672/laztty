use super::{AttachedWindow, Wake, hwnd};
use crate::session_wire::PlacementSize;
use crate::{
    host::{
        split_motion::SplitFrame,
        webview::{PaneWebView, WebViewCells},
    },
    keyboard::ShortcutState,
    watch::PathWatcher,
    webview::{FocusEvent, Page, Placement, WebView},
};
use anyhow::Result;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};

mod pointer;

#[derive(Default)]
pub(super) struct Configured {
    pane: Option<PaneWebView>,
    focused: bool,
    hover: bool,
    pub deadline: Option<Instant>,
    pub error: Option<String>,
    pub presented: Option<Placement>,
}

impl Configured {
    pub fn arm(&mut self) {
        self.deadline = Some(Instant::now() + Duration::from_millis(150));
    }

    pub fn view(&self) -> Option<&WebView> {
        self.pane.as_ref()?.view.as_ref()
    }

    pub fn focused(&self) -> bool {
        self.focused && self.view().is_some_and(WebView::has_native_focus)
    }

    pub fn place(&mut self, next: Option<Placement>) -> Result<()> {
        if let Some(view) = self.pane.as_mut().and_then(|pane| pane.view.as_mut()) {
            view.place(next)?;
        }
        Ok(())
    }
}

impl AttachedWindow {
    pub(super) fn reload_webview_config(&mut self, changed: bool, force: bool) {
        self.update_surface_shortcuts();
        if changed {
            self.restore_configured_focus();
            self.visual.surfaces.invalidate_order();
            self.visual.configured = Configured::default();
        }
        if let Some(view) = self.visual.configured.view() {
            view.set_modal_shortcuts(&self.shortcut.borrow().printable_shortcuts());
        }
        if (changed || force)
            && let Err(error) = self.load_configured()
        {
            self.configured_failed(error);
        }
    }

    fn load_configured(&mut self) -> Result<()> {
        let (Some(owner), Some(config)) = (self.active_pane(), &self.options.webview) else {
            return Ok(());
        };
        let web = self.visual.configured.pane.get_or_insert_with(|| {
            let mut web = PaneWebView::new(owner);
            let proxy = self.output_proxy.clone();
            web.assets = PathWatcher::web_assets(&config.html, move || {
                let _ = proxy.send_event(Wake::WebAssetsChanged);
            })
            .map_err(|error| tracing::warn!("watch WebView2 assets: {error:#}"))
            .ok();
            web
        });
        if let Some(watcher) = &mut web.assets
            && let Err(error) = watcher.refresh()
        {
            tracing::warn!("watch WebView2 assets: {error:#}");
        }
        if let Some(view) = &web.view {
            view.reload()?;
        } else {
            let page = Page::new(&config.html)?;
            let overlay = self.visual.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            let view = WebView::start(hwnd(&self.window)?, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?;
            ShortcutState::bind_webview(&self.shortcut, &view);
            web.view = Some(view);
        }
        self.visual.configured.error = None;
        self.window.request_redraw();
        Ok(())
    }

    pub(super) fn configured_failed(&mut self, error: anyhow::Error) {
        self.restore_configured_focus();
        tracing::warn!("WebView2: {error:#}");
        self.visual.configured.error = Some(format!("WebView2: {}", error.root_cause()));
        if let Some(web) = &mut self.visual.configured.pane {
            web.view = None;
            web.buttons = 0;
        }
        self.visual.configured.presented = None;
        self.window.request_redraw();
    }

    pub(super) fn poll_configured(&mut self) -> Result<()> {
        let Some(view) = self
            .visual
            .configured
            .pane
            .as_mut()
            .and_then(|web| web.view.as_mut())
        else {
            return Ok(());
        };
        let events = match view.poll() {
            Ok(events) => events,
            Err(error) => {
                self.configured_failed(error);
                return Ok(());
            }
        };
        let shortcuts = view.take_shortcuts();
        let mut release = false;
        for event in events {
            match event {
                FocusEvent::GotFocus if view.has_native_focus() && view.placement().is_some() => {
                    self.visual.configured.focused = true;
                    view.set_input_focus(true);
                }
                FocusEvent::MoveFocusRequested => release = true,
                FocusEvent::LostFocus => {
                    self.visual.configured.focused = false;
                    view.set_input_focus(false);
                }
                _ => {}
            }
        }
        if release {
            self.restore_terminal_focus();
        }
        for (action, _, _) in shortcuts {
            if !self.visual.configured.focused() {
                break;
            }
            self.perform(action, None)?;
        }
        self.reload_webview_config(false, false);
        self.window.request_redraw();
        Ok(())
    }

    pub(super) fn restore_terminal_focus(&mut self) {
        self.blur_surface();
        self.restore_configured_focus();
    }

    fn restore_configured_focus(&mut self) {
        if !std::mem::take(&mut self.visual.configured.focused) {
            return;
        }
        self.shortcut.borrow_mut().leader_deadline = None;
        if let Some(view) = self.visual.configured.view() {
            view.set_input_focus(false);
        }
        self.focus_terminal_hwnd();
    }

    pub(super) fn focus_terminal_hwnd(&self) {
        if let Ok(hwnd) = hwnd(&self.window) {
            // SAFETY: The HWND is live on this thread. Preserve another app's focus.
            unsafe {
                let focused = GetFocus();
                if GetActiveWindow() == hwnd && focused != hwnd {
                    // The composition controller owns its own IME context.
                    // End preedit while that child still has keyboard focus.
                    if windows_sys::Win32::UI::WindowsAndMessaging::IsChild(hwnd, focused) != 0 {
                        crate::keyboard::cancel_ime_composition(focused);
                    }
                    SetFocus(hwnd);
                }
            }
        }
    }

    pub(super) fn configured_placement(&self, split: Option<&SplitFrame>) -> Option<Placement> {
        if self.config.error.is_some() || self.modal.is_active() {
            return None;
        }
        let web = self.visual.configured.pane.as_ref()?;
        let config = self.options.webview.as_ref()?;
        let pane = self.scene.as_ref()?.pane(web.owner)?.placement;
        let body = self.body_grid();
        let cell = self.visual.renderer.cell_size();
        WebViewCells {
            owner: pane.id,
            origin: (i32::from(config.column), i32::from(config.row)),
            size: PlacementSize {
                rows: config.rows.get(),
                cols: config.columns.get(),
            },
            displacement: 0,
        }
        .placement(
            pane.rect,
            split,
            body,
            cell,
            self.visual.renderer.chrome_aperture_top(),
        )
    }
}
