mod geometry;
mod input;
mod wheel;

use super::pointer_capture::DragScrollTransition;
use super::{Host, is_window_drag_chord};
use crate::wheel_curve::{is_notched, wheel_rows, wheel_ticks};
use anyhow::{Context, Result};
use laztty_core::{Modifiers, MouseButton, MouseEvent, MousePixels};
use windows_sys::Win32::Foundation::POINT;
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton as WinitButton, WindowEvent},
};

#[derive(Clone, Copy)]
pub(super) enum PointerInput {
    Move,
    Button(ElementState, MouseButton),
    Wheel(i32),
}

pub(crate) fn client_point(position: PhysicalPosition<f64>) -> POINT {
    POINT {
        x: position.x.floor() as i32,
        y: position.y.floor() as i32,
    }
}

pub(crate) fn terminal_button(button: WinitButton) -> Option<MouseButton> {
    Some(match button {
        WinitButton::Left => MouseButton::Left,
        WinitButton::Middle => MouseButton::Middle,
        WinitButton::Right => MouseButton::Right,
        _ => return None,
    })
}

pub(crate) fn mouse_pixels(
    (x, y): (i64, i64),
    (cell_width, cell_height): (u32, u32),
) -> MousePixels {
    MousePixels {
        x: x.max(0) as u32,
        y: y.max(0) as u32,
        cell_width,
        cell_height,
    }
}

impl Host {
    pub(super) fn pointer_event(&mut self, event: WindowEvent) -> Result<()> {
        let input = match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                self.modifiers = Modifiers {
                    shift: state.shift_key(),
                    ctrl: state.control_key(),
                    alt: state.alt_key(),
                };
                self.super_pressed = state.super_key();
                return Ok(());
            }
            WindowEvent::CursorLeft { .. } => {
                self.webview_pointer_left();
                let (prev_pane, had_link) = self.pointer.on_cursor_left();
                self.chrome_pointer(None);
                if let Some(session) = prev_pane.and_then(|pane| self.session.session(pane)) {
                    session.clear_displayed_pointer();
                }
                if had_link {
                    self.invalidate();
                }
                return Ok(());
            }
            WindowEvent::CursorMoved { position, .. } => {
                let point = client_point(position);
                self.pointer.on_cursor_moved(point);
                self.chrome_pointer(Some(point));
                PointerInput::Move
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed {
                    self.cancel_wheel_animation();
                }
                let Some(button) = terminal_button(button) else {
                    return Ok(());
                };
                if state == ElementState::Pressed
                    && button == MouseButton::Left
                    && is_window_drag_chord(self.modifiers, self.super_pressed)
                    && self.window.is_resizable()
                    && self.window.fullscreen().is_none()
                {
                    self.restore_terminal_focus();
                    self.cancel_pointer();
                    self.window.drag_window().context("drag terminal window")?;
                    return Ok(());
                }
                PointerInput::Button(state, button)
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let Some(point) = self.pointer.position() else {
                    return Ok(());
                };
                let notched = is_notched(delta);
                if !notched {
                    // WebView hit testing may flush a pending paint first.
                    self.clear_wheel_animation();
                }
                if !self.pointer.blocks_chrome()
                    && !self.chrome.covers(point)
                    && self.webview_wheel(delta, point)?
                {
                    self.clear_wheel_animation();
                    return Ok(());
                }
                let hovered = self.pane_at_pixel(point).map(|(pane, _, _)| pane.id);
                if !self.pointer.has_terminal_gesture()
                    && hovered.is_none()
                    && self.chrome.tab_at(point).is_none()
                {
                    return Ok(());
                }
                if self.scroll_history_wheel(delta, point, hovered, notched) {
                    return Ok(());
                }
                self.clear_wheel_animation();
                let rows = wheel_rows(delta, self.renderer.cell_size().1, false);
                let ticks = wheel_ticks(&mut self.wheel_remainder, rows);
                if ticks == 0 {
                    return Ok(());
                }
                PointerInput::Wheel(ticks)
            }
            _ => return Ok(()),
        };
        self.pointer_input(input)
    }

    pub(super) fn cancel_pointer(&mut self) {
        if self.chrome.cancel_press(std::time::Instant::now()) {
            self.invalidate();
        }
        self.cancel_wheel_animation();
        if self.pointer.cancel_active_capture() == DragScrollTransition::Stopped {
            self.timers.clear_drag();
        }
        self.cancel_dnd_gesture();
    }

    /// Before another pane becomes active, end an application drag in the
    /// pane that received its press. The next active pane receives no release.
    pub(super) fn release_app_button(&mut self) {
        if let Some(held) = self.pointer.take_app_button()
            && let Some(session) = self.session.session(held.pane)
        {
            let _ = session.mouse_at(
                MouseEvent::Release(held.button),
                held.col,
                held.row,
                held.mods,
                held.pixels,
            );
        }
    }
}

pub(super) fn fraction_pixels(fraction: f64, cell_height: u32) -> u32 {
    (fraction * f64::from(cell_height))
        .round()
        .clamp(0., f64::from(cell_height.saturating_sub(1))) as u32
}

pub(crate) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}

#[cfg(test)]
mod tests;
