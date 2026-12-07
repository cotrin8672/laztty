use super::{
    Host, Wake,
    multiplexer::{PaneId, PaneRect},
    pointer::PointerInput,
};
use crate::{
    watch::WebAssetsWatcher,
    webview::{FocusEvent, Page, Placement, WebView},
};
use anyhow::Result;
use laztty_core::{InlineAnchor, MouseButton};
use laztty_render::GridPlacement;
use laztty_surface::CellSize;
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
    pub(super) owner: PaneId,
    assets: Option<WebAssetsWatcher>,
    pub(super) view: Option<WebView>,
    focused: bool,
    hovering: bool,
    buttons: u32,
}

impl PaneWebView {
    pub(super) fn new(owner: PaneId) -> Self {
        Self {
            owner,
            assets: None,
            view: None,
            focused: false,
            hovering: false,
            buttons: 0,
        }
    }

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
    fn mounted_cli_form(&self) -> Option<&super::forms::CliForm> {
        self.cli_form
            .as_ref()
            .filter(|form| form.pane.view.is_some())
    }

    fn active_webview(&self) -> Option<&PaneWebView> {
        self.mounted_cli_form()
            .map(|form| &form.pane)
            .or(self.webview.as_ref())
    }

    fn active_webview_mut(&mut self) -> Option<&mut PaneWebView> {
        match &mut self.cli_form {
            Some(form) if form.pane.view.is_some() => Some(&mut form.pane),
            _ => self.webview.as_mut(),
        }
    }

    pub(super) fn configure_webview(&mut self) {
        if self.mounted_cli_form().is_none() {
            self.restore_terminal_focus();
        }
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
            self.configured_webview_failed(error);
            return;
        }
        if self.webview_error.take().is_some() {
            self.invalidate();
        }
        self.place_webview((self.size.0, self.size.1));
    }

    pub(super) fn poll_webview(&mut self) {
        if let Some(view) = self.webview.as_mut().and_then(|web| web.view.as_mut()) {
            match view.poll() {
                Ok(events) if self.mounted_cli_form().is_none() => {
                    self.update_webview_focus(events)
                }
                Ok(_) => (),
                Err(error) => self.configured_webview_failed(error),
            }
        }
        self.poll_cli_form();
    }

    pub(super) fn update_webview_focus(&mut self, events: Vec<FocusEvent>) {
        for event in events {
            match event {
                FocusEvent::GotFocus => {
                    // A queued event can arrive after focus has already returned.
                    if unsafe { GetFocus() } != self.hwnd
                        && let Some(web) = self.active_webview_mut()
                    {
                        web.focused = true;
                    }
                }
                FocusEvent::LostFocus => {
                    if let Some(web) = self.active_webview_mut() {
                        web.focused = false;
                    }
                }
                FocusEvent::MoveFocusRequested => self.restore_terminal_focus(),
            }
        }
    }

    pub(super) fn pause_configured_webview(&mut self) {
        self.restore_terminal_focus();
        if self.cancel_webview_pointer()
            && let Some(view) = self.webview.as_mut().and_then(|web| web.view.as_mut())
            && let Err(error) = view.place(None)
        {
            self.configured_webview_failed(error);
        }
    }

    pub(super) fn webview_parent_moved(&mut self) {
        if let Some(view) = self.active_webview().and_then(|web| web.view.as_ref())
            && let Err(error) = view.parent_moved()
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn place_webview(&mut self, client: (u32, u32)) {
        if self
            .webview
            .as_ref()
            .is_some_and(|web| self.session.session(web.owner).is_none())
        {
            if self.mounted_cli_form().is_none() {
                self.restore_terminal_focus();
            }
            self.webview = None;
            self.webview_error = None;
            self.web_assets_deadline = None;
        }
        let Some(web) = self.active_webview() else {
            return;
        };
        if web.view.is_none() {
            return;
        }
        let placement = if self.window.is_minimized() == Some(true)
            || self.command_palette.is_some()
            || self.search.is_some()
            || self.copy_mode
            || (self.mounted_cli_form().is_none() && self.config_error.is_some())
        {
            None
        } else {
            let top = self.renderer.content_top();
            let footer = self.renderer.reserved_height().saturating_sub(top);
            let cells = if let Some(form) = self.mounted_cli_form() {
                match self.form_anchor() {
                    Some(InlineAnchor::Positioned { row, col }) => {
                        Some(((i32::from(col), row), form.size))
                    }
                    _ => None,
                }
            } else {
                self.options.webview.as_ref().map(|config| {
                    (
                        (i32::from(config.column), i32::from(config.row)),
                        CellSize {
                            rows: config.rows.get(),
                            cols: config.columns.get(),
                        },
                    )
                })
            };
            let grid = GridPlacement {
                origin: (0, i32::try_from(top).unwrap_or(i32::MAX)),
                viewport: (client.0, client.1.saturating_sub(footer)),
            };
            self.session
                .visible_rect(web.owner)
                .zip(cells)
                .and_then(|(pane, (at, size))| {
                    placement(at, size, pane, self.renderer.cell_size(), grid, 0)
                })
        };
        if placement.is_none() {
            self.restore_terminal_focus();
            if !self.cancel_webview_pointer() {
                return;
            }
        }
        if let Some(view) = self.active_webview_mut().and_then(|web| web.view.as_mut())
            && let Err(error) = view.place(placement)
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn webview_focused(&self) -> bool {
        let Some(web) = self.active_webview().filter(|web| web.view.is_some()) else {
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
        if let Some(web) = self.active_webview_mut() {
            web.focused = false;
        }
    }

    pub(super) fn webview_pointer(&mut self, input: PointerInput, point: POINT) -> Result<bool> {
        let pressed = matches!(input, PointerInput::Button(ElementState::Pressed, _));
        if pressed && self.active_webview().is_some_and(|web| web.view.is_some()) {
            self.flush_keyboard(true)?;
        }
        let Some(placement) = self
            .active_webview()
            .and_then(|web| web.view.as_ref())
            .and_then(WebView::placement)
        else {
            return Ok(false);
        };
        let (point, inside) = pointer_in_viewport(placement, point);
        if pressed
            && inside
            && let Some(form) = self.mounted_cli_form()
        {
            self.activate_pane(form.pane.owner)?;
            if self.mounted_cli_form().is_none() {
                return Ok(true);
            }
        }
        if !inside && !self.webview_pointer_left() {
            return Ok(false);
        }
        let should_focus = pressed && !self.webview_focused();
        // Input state and the terminal IME state are updated together below.
        let web = match &mut self.cli_form {
            Some(form) if form.pane.view.is_some() => Some(&mut form.pane),
            _ => self.webview.as_mut(),
        };
        let Some(web) = web else {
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

    pub(super) fn webview_pointer_left(&mut self) -> bool {
        if let Some(web) = self.active_webview_mut()
            && let Err(error) = web.pointer_left()
        {
            self.webview_failed(error);
            return false;
        }
        true
    }

    pub(super) fn webview_capture_lost(&mut self) {
        // Winit releases capture before sending a normal button-up event.
        if self.active_webview().is_some_and(|web| web.buttons != 0) {
            self.cancel_webview_pointer();
        }
    }

    fn cancel_webview_pointer(&mut self) -> bool {
        if let Some(web) = self.active_webview_mut()
            && let Err(error) = web.cancel_pointer()
        {
            self.webview_failed(error);
            return false;
        }
        true
    }

    pub(super) fn commit_webview_composition(&mut self) -> Result<()> {
        if let Err(error) = self.renderer.commit_composition() {
            if self.active_webview().is_some_and(|web| web.view.is_some()) {
                self.webview_failed(error.into());
            } else {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn webview_failed(&mut self, error: anyhow::Error) {
        if self.mounted_cli_form().is_some() {
            self.form_failed(error);
        } else {
            self.configured_webview_failed(error);
        }
    }

    fn configured_webview_failed(&mut self, error: anyhow::Error) {
        if self.mounted_cli_form().is_none() {
            self.restore_terminal_focus();
        }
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
    (column, row): (i32, i32),
    size: CellSize,
    pane: PaneRect,
    cell_size: (u32, u32),
    body: GridPlacement,
    displacement: u32,
) -> Option<Placement> {
    let grid = body.at_cell((pane.x, pane.y), cell_size);
    let [pane_left, pane_top, pane_width, pane_height] =
        grid.clip_grid((pane.w, pane.h), cell_size)?;
    let pane_right = i64::from(pane_left) + i64::from(pane_width);
    let pane_bottom = i64::from(pane_top) + i64::from(pane_height);
    let (left, top) = grid.cell_pixel((column, row), cell_size);
    let top = top.checked_add(i64::from(displacement))?;
    let right = left.checked_add(i64::from(size.cols) * i64::from(cell_size.0))?;
    let bottom = top.checked_add(i64::from(size.rows) * i64::from(cell_size.1))?;
    let clip_left = left.max(i64::from(pane_left));
    let clip_top = top.max(i64::from(pane_top));
    let clip_right = right.min(pane_right);
    let clip_bottom = bottom.min(pane_bottom);
    if clip_right <= clip_left || clip_bottom <= clip_top {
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
            left: i32::try_from(clip_left - left).ok()?,
            top: i32::try_from(clip_top - top).ok()?,
            right: i32::try_from(clip_right - left).ok()?,
            bottom: i32::try_from(clip_bottom - top).ok()?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(viewport: (u32, u32)) -> GridPlacement {
        GridPlacement {
            origin: (0, 1),
            viewport,
        }
    }

    #[test]
    fn clip_respects_pane_and_body_without_resizing_the_viewport() {
        let size = CellSize { cols: 8, rows: 5 };
        let pane = PaneRect {
            x: 4,
            y: 2,
            w: 8,
            h: 5,
        };
        let clipped = placement((6, 2), size, pane, (10, 20), body((185, 125)), 0).unwrap();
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
        let restored = placement((6, 2), size, wider, (10, 20), body((200, 200)), 0).unwrap();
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
        assert!(placement((6, 2), size, pane, (10, 20), body((99, 125)), 0).is_none());
        let (inside_point, inside) = pointer_in_viewport(clipped, POINT { x: 119, y: 124 });
        assert_eq!((inside_point.x, inside_point.y, inside), (19, 43, true));
        assert!(!pointer_in_viewport(clipped, POINT { x: 120, y: 124 }).1);
        assert!(!pointer_in_viewport(clipped, POINT { x: 119, y: 125 }).1);
    }

    #[test]
    fn scrolled_anchor_keeps_its_negative_origin_and_only_routes_visible_pixels() {
        let size = CellSize { cols: 4, rows: 4 };
        let pane = PaneRect {
            x: 2,
            y: 1,
            w: 8,
            h: 8,
        };
        let placed = |row| placement((1, row), size, pane, (10, 20), body((120, 180)), 0);
        let initial = placed(1).unwrap();
        let clipped = placed(-2).unwrap();
        assert_eq!(initial.bounds.top, 41);
        assert_eq!(
            clipped.bounds,
            RECT {
                left: 30,
                top: -19,
                right: 70,
                bottom: 61
            }
        );
        assert_eq!(
            clipped.clip,
            RECT {
                left: 0,
                top: 40,
                right: 40,
                bottom: 80
            }
        );
        assert!(!pointer_in_viewport(clipped, POINT { x: 30, y: 20 }).1);
        let (point, inside) = pointer_in_viewport(clipped, POINT { x: 30, y: 21 });
        assert_eq!((point.x, point.y, inside), (0, 40, true));
        assert!(placed(-4).is_none());
        assert_eq!(placed(1), Some(initial));
    }
}
