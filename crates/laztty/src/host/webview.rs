use super::{
    Host, Wake,
    multiplexer::{PaneId, PaneRect},
    pointer::PointerInput,
};
use crate::{
    config::GridWebViewConfig,
    watch::WebAssetsWatcher,
    webview::{FocusEvent, Page, Placement, WebView},
};
use anyhow::Result;
use laztty_core::MouseButton;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL as CTRL_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON as LEFT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON as MIDDLE_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON as RIGHT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT as SHIFT_MASK,
};
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::WM_MOUSELEAVE,
        Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus},
        WindowsAndMessaging::{
            IsChild, WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        },
    },
};
use winit::{event::ElementState, window::CursorIcon};

pub(super) struct PaneWebView {
    owner: PaneId,
    assets: Option<WebAssetsWatcher>,
    view: Option<WebView>,
    focused: bool,
    hovering: bool,
    buttons: u32,
}

impl PaneWebView {
    fn pointer_left(&mut self) -> Result<()> {
        if std::mem::take(&mut self.hovering)
            && let Some(view) = &self.view
        {
            view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)?;
        }
        Ok(())
    }

    fn cancel_pointer(&mut self) -> Result<()> {
        let mut buttons = std::mem::take(&mut self.buttons);
        if let Some(view) = &self.view {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, up) = button_message(button);
                if buttons & mask != 0 {
                    buttons &= !mask;
                    // End the drag outside the viewport to avoid a click on capture loss.
                    view.mouse(up, buttons, 0, -1, -1)?;
                }
            }
        }
        self.pointer_left()
    }
}

impl Host {
    pub(super) fn configure_webview(&mut self) {
        self.restore_terminal_focus();
        self.webview = None;
        self.webview_error = None;
        self.web_assets_deadline = None;
        let Some(config) = &self.options.webview else {
            return;
        };
        let proxy = self.output_proxy.clone();
        let assets = WebAssetsWatcher::new(&config.html, move || {
            let _ = proxy.send_event(Wake::WebAssetsChanged);
        })
        .map_err(|error| eprintln!("laztty: watch WebView2 assets: {error:#}"))
        .ok();
        self.webview = Some(PaneWebView {
            owner: self.session.active_id(),
            assets,
            view: None,
            focused: false,
            hovering: false,
            buttons: 0,
        });
        self.load_webview();
    }

    pub(super) fn reload_webview(&mut self) {
        if let Some(watcher) = self.webview.as_mut().and_then(|web| web.assets.as_mut())
            && let Err(error) = watcher.refresh()
        {
            eprintln!("laztty: watch WebView2 assets: {error:#}");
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
            web.view = Some(WebView::start(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?);
            Ok(())
        })();
        if let Err(error) = result {
            self.webview_failed(error);
            return;
        }
        if self.webview_error.take().is_some() {
            self.invalidate();
        }
        self.place_webview((self.size.0, self.size.1));
    }

    pub(super) fn poll_webview(&mut self) {
        let Some(view) = self.webview.as_mut().and_then(|web| web.view.as_mut()) else {
            return;
        };
        match view.poll() {
            Ok(events) => {
                for event in events {
                    match event {
                        FocusEvent::GotFocus => {
                            // A queued event can arrive after focus has already returned.
                            if unsafe { GetFocus() } != self.hwnd
                                && let Some(web) = &mut self.webview
                            {
                                web.focused = true;
                            }
                        }
                        FocusEvent::LostFocus => {
                            if let Some(web) = &mut self.webview {
                                web.focused = false;
                            }
                        }
                        FocusEvent::MoveFocusRequested => self.restore_terminal_focus(),
                    }
                }
            }
            Err(error) => self.webview_failed(error),
        }
    }

    pub(super) fn webview_parent_moved(&mut self) {
        if let Some(view) = self.webview.as_ref().and_then(|web| web.view.as_ref())
            && let Err(error) = view.parent_moved()
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn place_webview(&mut self, client: (u32, u32)) {
        let Some(web) = &self.webview else {
            return;
        };
        if self.session.session(web.owner).is_none() {
            self.restore_terminal_focus();
            self.webview = None;
            self.webview_error = None;
            self.web_assets_deadline = None;
            return;
        }
        if web.view.is_none() {
            return;
        }
        let placement = if self.window.is_minimized() == Some(true)
            || self.command_palette.is_some()
            || self.search.is_some()
            || self.copy_mode
            || self.config_error.is_some()
        {
            None
        } else {
            let top = self.renderer.content_top();
            let footer = self.renderer.reserved_height().saturating_sub(top);
            self.session
                .visible_rect(web.owner)
                .zip(self.options.webview.as_ref())
                .and_then(|(pane, config)| {
                    placement(
                        config,
                        pane,
                        self.renderer.cell_size(),
                        top,
                        (client.0, client.1.saturating_sub(footer)),
                    )
                })
        };
        if placement.is_none() {
            self.cancel_webview_pointer();
            self.restore_terminal_focus();
        }
        if let Some(view) = self.webview.as_mut().and_then(|web| web.view.as_mut())
            && let Err(error) = view.place(placement)
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn webview_focused(&self) -> bool {
        let Some(web) = self.webview.as_ref().filter(|web| web.view.is_some()) else {
            return false;
        };
        unsafe {
            let focus = GetFocus();
            focus != self.hwnd
                && (IsChild(self.hwnd, focus) != 0
                    || (web.focused && GetActiveWindow() == self.hwnd))
        }
    }

    pub(super) fn restore_terminal_focus(&mut self) {
        if self.webview_focused() {
            // From this window's browser child to the terminal HWND. Do not
            // activate a background window if the user switched applications.
            unsafe { SetFocus(self.hwnd) };
        }
        if let Some(web) = &mut self.webview {
            web.focused = false;
        }
    }

    pub(super) fn webview_pointer(&mut self, input: PointerInput, point: POINT) -> Result<bool> {
        let pressed = matches!(input, PointerInput::Button(ElementState::Pressed, _));
        if pressed && self.webview.as_ref().is_some_and(|web| web.view.is_some()) {
            self.flush_keyboard(true)?;
        }
        let Some(placement) = self
            .webview
            .as_ref()
            .and_then(|web| web.view.as_ref())
            .and_then(WebView::placement)
        else {
            return Ok(false);
        };
        let (point, inside) = pointer_in_viewport(placement, point);
        if !inside {
            self.webview_pointer_left();
        }
        let should_focus = pressed && !self.webview_focused();
        let Some(web) = &mut self.webview else {
            return Ok(false);
        };
        let Some(view) = &web.view else {
            return Ok(false);
        };
        let routed = inside || web.buttons != 0;
        let (message, data) = match input {
            PointerInput::Move if routed => (WM_MOUSEMOVE, 0),
            PointerInput::Button(ElementState::Pressed, button) if routed => {
                let (mask, down, _) = button_message(button);
                web.buttons |= mask;
                (down, 0)
            }
            PointerInput::Button(ElementState::Released, button) => {
                let (mask, _, up) = button_message(button);
                if web.buttons & mask == 0 {
                    return Ok(false);
                }
                web.buttons &= !mask;
                (up, 0)
            }
            PointerInput::Wheel(ticks) if routed => (
                WM_MOUSEWHEEL,
                ticks.saturating_mul(WHEEL_DELTA as i32) as u32,
            ),
            _ => {
                if pressed {
                    self.restore_terminal_focus();
                }
                return Ok(false);
            }
        };
        let keys = web.buttons
            | (u32::from(self.modifiers.shift) * SHIFT_MASK.0 as u32)
            | (u32::from(self.modifiers.ctrl) * CTRL_MASK.0 as u32);
        let entered = inside && !web.hovering;
        let result = (|| {
            if should_focus {
                view.focus()?;
                web.focused = true;
                self.preedit = None;
                self.composing = false;
                self.legacy_surrogate = None;
                self.suppressed_char_scans.fill(false);
            }
            if entered {
                web.hovering = true;
                self.hover_cell = None;
                self.hover_pane = None;
                self.link_cursor = false;
                self.window.set_cursor(CursorIcon::Default);
            }
            view.mouse(message, keys, data, point.x, point.y)
        })();
        if let Err(error) = result {
            self.webview_failed(error);
        }
        if entered {
            self.invalidate();
        }
        Ok(true)
    }

    pub(super) fn webview_pointer_left(&mut self) {
        if let Some(web) = &mut self.webview
            && let Err(error) = web.pointer_left()
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn webview_capture_lost(&mut self) {
        // Winit releases capture before sending a normal button-up event.
        if self.webview.as_ref().is_some_and(|web| web.buttons != 0) {
            self.cancel_webview_pointer();
        }
    }

    fn cancel_webview_pointer(&mut self) {
        if let Some(web) = &mut self.webview
            && let Err(error) = web.cancel_pointer()
        {
            self.webview_failed(error);
        }
    }

    fn webview_failed(&mut self, error: anyhow::Error) {
        self.restore_terminal_focus();
        if let Some(web) = &mut self.webview {
            web.view = None;
            web.hovering = false;
            web.buttons = 0;
        }
        let message = format!("WebView2: {error:#}").replace(['\r', '\n'], " ");
        eprintln!("laztty: {message}");
        self.webview_error = Some(message);
        self.invalidate();
    }
}

fn button_message(button: MouseButton) -> (u32, u32, u32) {
    match button {
        MouseButton::Left => (LEFT_MASK.0 as u32, WM_LBUTTONDOWN, WM_LBUTTONUP),
        MouseButton::Middle => (MIDDLE_MASK.0 as u32, WM_MBUTTONDOWN, WM_MBUTTONUP),
        MouseButton::Right => (RIGHT_MASK.0 as u32, WM_RBUTTONDOWN, WM_RBUTTONUP),
    }
}

fn pointer_in_viewport(placement: Placement, point: POINT) -> (POINT, bool) {
    let point = POINT {
        x: point.x.saturating_sub(placement.bounds.left),
        y: point.y.saturating_sub(placement.bounds.top),
    };
    let inside = (placement.clip.left..placement.clip.right).contains(&point.x)
        && (placement.clip.top..placement.clip.bottom).contains(&point.y);
    (point, inside)
}

fn placement(
    config: &GridWebViewConfig,
    pane: PaneRect,
    (cell_width, cell_height): (u32, u32),
    content_top: u32,
    (body_right, body_bottom): (u32, u32),
) -> Option<Placement> {
    let cell_width = u64::from(cell_width);
    let cell_height = u64::from(cell_height);
    let content_top = u64::from(content_top);
    let left = (u64::from(pane.x) + u64::from(config.column)) * cell_width;
    let top = content_top + (u64::from(pane.y) + u64::from(config.row)) * cell_height;
    let right = left + u64::from(config.columns.get()) * cell_width;
    let bottom = top + u64::from(config.rows.get()) * cell_height;
    let pane_right = (u64::from(pane.x) + u64::from(pane.w)) * cell_width;
    let pane_bottom = content_top + (u64::from(pane.y) + u64::from(pane.h)) * cell_height;
    let clipped_right = right.min(pane_right).min(u64::from(body_right));
    let clipped_bottom = bottom.min(pane_bottom).min(u64::from(body_bottom));
    if clipped_right <= left || clipped_bottom <= top {
        return None;
    }
    Some(Placement {
        bounds: RECT {
            left: i32::try_from(left).ok()?,
            top: i32::try_from(top).ok()?,
            right: i32::try_from(right).ok()?,
            bottom: i32::try_from(bottom).ok()?,
        },
        clip: RECT {
            left: 0,
            top: 0,
            right: i32::try_from(clipped_right - left).ok()?,
            bottom: i32::try_from(clipped_bottom - top).ok()?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;

    #[test]
    fn clip_respects_pane_and_body_without_resizing_the_viewport() {
        let config = GridWebViewConfig {
            html: "index.html".into(),
            column: 6,
            row: 2,
            columns: NonZeroU16::new(8).unwrap(),
            rows: NonZeroU16::new(5).unwrap(),
        };
        let pane = PaneRect {
            x: 4,
            y: 2,
            w: 8,
            h: 5,
        };
        let clipped = placement(&config, pane, (10, 20), 1, (185, 125)).unwrap();
        assert_eq!(
            clipped.bounds,
            RECT {
                left: 100,
                top: 81,
                right: 180,
                bottom: 181
            }
        );
        assert_eq!(
            clipped.clip,
            RECT {
                left: 0,
                top: 0,
                right: 20,
                bottom: 44
            }
        );

        let wider = PaneRect {
            w: 14,
            h: 7,
            ..pane
        };
        let restored = placement(&config, wider, (10, 20), 1, (200, 200)).unwrap();
        assert_eq!(restored.bounds, clipped.bounds);
        assert_eq!(
            restored.clip,
            RECT {
                left: 0,
                top: 0,
                right: 80,
                bottom: 100
            }
        );
        assert!(placement(&config, pane, (10, 20), 1, (99, 125)).is_none());
        let (inside_point, inside) = pointer_in_viewport(clipped, POINT { x: 119, y: 124 });
        assert_eq!((inside_point.x, inside_point.y, inside), (19, 43, true));
        assert!(!pointer_in_viewport(clipped, POINT { x: 120, y: 124 }).1);
        assert!(!pointer_in_viewport(clipped, POINT { x: 119, y: 125 }).1);
    }
}
