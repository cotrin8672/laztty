use laztty_terminal_api::{Modifiers, MouseButton};
use rune_window::event::{ElementState, MouseScrollDelta};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL as CTRL_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON as LEFT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON as MIDDLE_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON as RIGHT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT as SHIFT_MASK,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
pub(crate) fn mouse_keys(buttons: u32, modifiers: Modifiers) -> u32 {
    buttons
        | (u32::from(modifiers.shift) * SHIFT_MASK.0 as u32)
        | (u32::from(modifiers.ctrl) * CTRL_MASK.0 as u32)
}

pub(crate) fn wheel_deltas(delta: MouseScrollDelta) -> (i32, i32) {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            let notch = f64::from(WHEEL_DELTA);
            (f64::from(x) * notch, f64::from(y) * notch)
        }
        MouseScrollDelta::PixelDelta(pixels) => (pixels.x, pixels.y),
    };
    // Rune window reverses WM_MOUSEHWHEEL to report positive travel to the left.
    ((-x).round() as i32, y.round() as i32)
}

pub(crate) fn wheel_events(delta: MouseScrollDelta) -> impl Iterator<Item = (u32, u32)> {
    let (x, y) = wheel_deltas(delta);
    [
        (WM_MOUSEHWHEEL, x.cast_unsigned()),
        (WM_MOUSEWHEEL, y.cast_unsigned()),
    ]
    .into_iter()
    .filter(|&(_, amount)| amount != 0)
}

pub(crate) fn button_message(button: MouseButton) -> (u32, u32, u32) {
    match button {
        MouseButton::Left => (LEFT_MASK.0 as u32, WM_LBUTTONDOWN, WM_LBUTTONUP),
        MouseButton::Middle => (MIDDLE_MASK.0 as u32, WM_MBUTTONDOWN, WM_MBUTTONUP),
        MouseButton::Right => (RIGHT_MASK.0 as u32, WM_RBUTTONDOWN, WM_RBUTTONUP),
    }
}

pub(crate) fn mouse_message(
    buttons: &mut u32,
    button: Option<(ElementState, MouseButton)>,
) -> Option<u32> {
    let Some((state, button)) = button else {
        return Some(WM_MOUSEMOVE);
    };
    let (mask, down, up) = button_message(button);
    if state == ElementState::Pressed {
        *buttons |= mask;
        Some(down)
    } else if *buttons & mask != 0 {
        *buttons &= !mask;
        Some(up)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_scroll_delta_preserves_twos_complement() {
        let events: Vec<_> = wheel_events(MouseScrollDelta::LineDelta(1.0, -1.0)).collect();
        let negative = (-i32::try_from(WHEEL_DELTA).unwrap()).cast_unsigned();
        assert_eq!(
            events,
            vec![(WM_MOUSEHWHEEL, negative), (WM_MOUSEWHEEL, negative)]
        );
    }
}
