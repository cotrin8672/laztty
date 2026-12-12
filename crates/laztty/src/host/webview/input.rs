use super::{WebViewTarget, placement::pointer_in_viewport};
use crate::host::{Host, pointer::PointerInput};
use crate::webview::WebView;
use anyhow::Result;
use laztty_core::{Modifiers, MouseButton};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL as CTRL_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON as LEFT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON as MIDDLE_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON as RIGHT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT as SHIFT_MASK,
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{
            WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
            WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        },
    },
};
use winit::{
    event::{ElementState, MouseScrollDelta},
    window::CursorIcon,
};

impl Host {
    fn locate_webview(&self, target: &WebViewTarget, point: POINT) -> Option<(POINT, bool)> {
        let web = self.pane_webview(target)?;
        if !web.interactive {
            return None;
        }
        let rect = self
            .presented_webviews
            .iter()
            .find(|(id, _)| id == target)?
            .1;
        Some(pointer_in_viewport(rect, point))
    }

    fn webview_hit(&self, point: POINT) -> Option<(WebViewTarget, POINT, bool)> {
        if let Some(target) = &self.webview_capture
            && let Some((local, inside)) = self.locate_webview(target, point)
        {
            return Some((target.clone(), local, inside));
        }
        self.webview_hit_at(point)
            .map(|(target, local)| (target, local, true))
    }

    fn webview_hit_at(&self, point: POINT) -> Option<(WebViewTarget, POINT)> {
        if self.chrome.covers(point) {
            return None;
        }
        self.presented_webviews
            .iter()
            .rev()
            .find_map(|(target, rect)| {
                let web = self.pane_webview(target)?;
                let (local, inside) = pointer_in_viewport(*rect, point);
                (web.interactive && inside).then(|| (target.clone(), local))
            })
    }

    fn prepare_webview_hit_geometry(&mut self) -> Result<bool> {
        // Split input uses the last displayed frame. Advancing the clock here
        // can move the divider across the pointer after the physical click.
        if self.split_transition.is_some() {
            return Ok(true);
        }
        if self.scroll_pending || self.renderer.composition_pending() {
            self.paint()?;
        }
        Ok(!self.scroll_pending && !self.renderer.composition_pending())
    }

    pub(in crate::host) fn webview_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
    ) -> Result<bool> {
        if self.webview_focus.is_none() {
            return Ok(false);
        }
        if !self.prepare_webview_hit_geometry()? {
            return Ok(true);
        }
        let Some((target, local)) = self.webview_hit_at(point) else {
            return Ok(false);
        };
        if !self.webview_accepts_keyboard(&target) {
            return Ok(false);
        }
        let Some(web) = self.pane_webview(&target) else {
            return Ok(false);
        };
        let Some(view) = &web.view else {
            return Ok(false);
        };
        let keys = mouse_keys(web.buttons, self.modifiers);
        let (horizontal, vertical) = wheel_deltas(delta);
        for (message, data) in [(WM_MOUSEHWHEEL, horizontal), (WM_MOUSEWHEEL, vertical)] {
            if data != 0
                && let Err(error) = view.mouse(message, keys, data as u32, local.x, local.y)
            {
                self.webview_failed(&target, error);
                break;
            }
        }
        Ok(true)
    }

    pub(in crate::host) fn webview_pointer(
        &mut self,
        input: PointerInput,
        point: POINT,
    ) -> Result<bool> {
        let pressed = matches!(input, PointerInput::Button(ElementState::Pressed, _));
        if pressed {
            if !self.webview_order.is_empty() {
                self.flush_keyboard(true)?;
            }
            if self.exit || !self.prepare_webview_hit_geometry()? {
                return Ok(true);
            }
        } else if self.split_transition.is_none()
            && (self.scroll_pending || self.renderer.composition_pending())
            && self.webview_capture.is_none()
        {
            return Ok(false);
        }
        let Some((target, mut local, mut inside)) = self.webview_hit(point) else {
            self.webview_pointer_left();
            if pressed {
                self.restore_terminal_focus();
            }
            return Ok(false);
        };
        // A failed present can leave the previous frame visible while its
        // controller has already been hidden. Consume this hit without
        // synthesizing a press in the controller or the pane underneath.
        if self
            .webview_for(&target)
            .and_then(WebView::placement)
            .is_none()
        {
            self.clear_webview_pointer(&target);
            return Ok(true);
        }
        if pressed
            && inside
            && target != WebViewTarget::Configured
            && let Some(owner) = self.pane_webview(&target).map(|web| web.owner)
            && owner != self.session.active_id()
        {
            self.activate_pane(owner)?;
            let Some((current, new_local, new_inside)) = self.webview_hit(point) else {
                return Ok(true);
            };
            if current != target {
                return Ok(true);
            }
            local = new_local;
            inside = new_inside;
        }
        let hover = inside.then_some(&target);
        if self.webview_hover.as_ref() != hover {
            self.webview_pointer_left();
            self.webview_hover = hover.cloned();
            if inside {
                self.pointer.clear_hover_for_webview();
                self.window.set_cursor(CursorIcon::Default);
                self.invalidate();
            }
        }

        let result = self.send_webview_pointer(&target, input, local, pressed);
        match result {
            Ok(handled) => Ok(handled),
            Err(error) => {
                self.webview_failed(&target, error);
                Ok(true)
            }
        }
    }

    fn send_webview_pointer(
        &mut self,
        target: &WebViewTarget,
        input: PointerInput,
        point: POINT,
        pressed: bool,
    ) -> Result<bool> {
        if pressed {
            self.focus_webview(target)?;
        }
        let modifiers = self.modifiers;
        let Some(web) = self.pane_webview_mut(target) else {
            return Ok(false);
        };
        let Some(view) = &web.view else {
            return Ok(false);
        };
        let (message, data) = match input {
            PointerInput::Move => (WM_MOUSEMOVE, 0),
            PointerInput::Button(ElementState::Pressed, button) => {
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
            PointerInput::Wheel(_) => return Ok(false),
        };
        let buttons = web.buttons;
        let keys = mouse_keys(buttons, modifiers);
        let sent = view.mouse(message, keys, data, point.x, point.y);
        self.webview_capture = (buttons != 0).then(|| target.clone());
        sent.map(|()| true)
    }

    pub(in crate::host) fn webview_pointer_left(&mut self) {
        if let Some(target) = self.webview_hover.take()
            && let Some(view) = self.webview_for(&target)
            && let Err(error) = view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
        {
            self.webview_failed(&target, error);
        }
    }

    pub(in crate::host) fn webview_capture_lost(&mut self) {
        if let Some(target) = self.webview_capture.clone() {
            self.clear_webview_pointer(&target);
        }
    }

    pub(super) fn clear_webview_pointer(&mut self, target: &WebViewTarget) {
        if self.webview_capture.as_ref() == Some(target) {
            self.webview_capture = None;
            if let Some(web) = self.pane_webview_mut(target)
                && let Err(error) = web.cancel_buttons()
            {
                tracing::warn!("cancel WebView2 mouse input: {error:#}");
            }
        }
        if self.webview_hover.as_ref() == Some(target) {
            self.webview_hover = None;
            if let Some(view) = self.webview_for(target)
                && let Err(error) = view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
            {
                tracing::warn!("leave WebView2: {error:#}");
            }
        }
    }
}

fn mouse_keys(buttons: u32, modifiers: Modifiers) -> u32 {
    buttons
        | (u32::from(modifiers.shift) * SHIFT_MASK.0 as u32)
        | (u32::from(modifiers.ctrl) * CTRL_MASK.0 as u32)
}

pub(super) fn wheel_deltas(delta: MouseScrollDelta) -> (i32, i32) {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            let notch = f64::from(WHEEL_DELTA);
            (f64::from(x) * notch, f64::from(y) * notch)
        }
        MouseScrollDelta::PixelDelta(pixels) => (pixels.x, pixels.y),
    };
    // Winit reverses WM_MOUSEHWHEEL to report positive travel to the left.
    ((-x).round() as i32, y.round() as i32)
}

pub(super) fn button_message(button: MouseButton) -> (u32, u32, u32) {
    match button {
        MouseButton::Left => (LEFT_MASK.0 as u32, WM_LBUTTONDOWN, WM_LBUTTONUP),
        MouseButton::Middle => (MIDDLE_MASK.0 as u32, WM_MBUTTONDOWN, WM_MBUTTONUP),
        MouseButton::Right => (RIGHT_MASK.0 as u32, WM_RBUTTONDOWN, WM_RBUTTONUP),
    }
}
