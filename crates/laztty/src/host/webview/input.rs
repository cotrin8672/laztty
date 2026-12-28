use laztty_terminal_api::{Modifiers, MouseButton};
use windows_sys::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use winit::event::{ElementState, MouseScrollDelta};
pub(crate) fn mouse_keys(buttons: u32, modifiers: Modifiers) -> u32 {
    buttons | (u32::from(modifiers.shift) * MK_SHIFT) | (u32::from(modifiers.ctrl) * MK_CONTROL)
}

pub(crate) fn wheel_deltas(delta: MouseScrollDelta) -> (i32, i32) {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            let notch = f64::from(WHEEL_DELTA);
            (f64::from(x) * notch, f64::from(y) * notch)
        }
        MouseScrollDelta::PixelDelta(pixels) => (pixels.x, pixels.y),
    };
    // Winit already inverted WM_MOUSEHWHEEL. CEF OSR also uses positive
    // left/up, so these deltas are ready for SendMouseWheelEvent.
    (x.round() as i32, y.round() as i32)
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
        MouseButton::Left => (MK_LBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP),
        MouseButton::Middle => (MK_MBUTTON, WM_MBUTTONDOWN, WM_MBUTTONUP),
        MouseButton::Right => (MK_RBUTTON, WM_RBUTTONDOWN, WM_RBUTTONUP),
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
        let events: Vec<_> = wheel_events(MouseScrollDelta::LineDelta(-1.0, -1.0)).collect();
        let negative = (-i32::try_from(WHEEL_DELTA).unwrap()).cast_unsigned();
        assert_eq!(
            events,
            vec![(WM_MOUSEHWHEEL, negative), (WM_MOUSEWHEEL, negative)]
        );
    }
}
