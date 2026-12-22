use super::{AttachedWindow, GuiEvent, WM_DISPLAYCHANGE, WindowEvent, hwnd};
use rune_window::event::ElementState;
use windows_sys::Win32::{Foundation::HWND, UI::Input::KeyboardAndMouse::GetCapture};

pub(super) fn update_taskbar(event: &GuiEvent) -> bool {
    matches!(
        event,
        GuiEvent::Message(WM_DISPLAYCHANGE, _, _)
            | GuiEvent::Rune(
                WindowEvent::Focused(_)
                    | WindowEvent::Resized(_)
                    | WindowEvent::ScaleFactorChanged { .. }
                    | WindowEvent::Moved(_)
            )
    )
}

pub(super) fn attachment_active(owner: HWND, foreground: HWND, active: HWND) -> bool {
    foreground == owner || (foreground.is_null() && active == owner)
}

// Capture loss is queued. The same HWND might already own a new gesture.
fn cancel_lost_capture(window: HWND, capture: HWND, cancel: impl FnOnce()) {
    if capture != window {
        cancel();
    }
}

impl AttachedWindow {
    pub(super) fn cancel_lost_capture(&mut self) -> anyhow::Result<()> {
        // SAFETY: GetCapture has no input and may return a null window handle.
        let capture = unsafe { GetCapture() };
        cancel_lost_capture(hwnd(&self.window)?, capture, || self.release_pointer());
        Ok(())
    }
}

pub(super) fn key_interrupts_wheel(copying: bool, state: ElementState, synthetic: bool) -> bool {
    !copying && !synthetic && state == ElementState::Pressed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn moving_focus_into_a_controller_keeps_the_attachment_active_on_a_private_desktop() {
        let (mut owner, mut other) = (0u8, 0u8);
        let window = ptr::from_mut(&mut owner).cast();
        let other = ptr::from_mut(&mut other).cast();
        assert!(attachment_active(window, ptr::null_mut(), window));
        assert!(attachment_active(window, window, ptr::null_mut()));
        assert!(!attachment_active(window, other, window));
        assert!(!attachment_active(window, ptr::null_mut(), other));
    }

    #[test]
    fn delayed_capture_loss_preserves_a_new_gesture_only_on_the_same_window() {
        let (mut owner, mut other) = (0u8, 0u8);
        let window = ptr::from_mut(&mut owner).cast();
        let mut cancellations = 0;
        cancel_lost_capture(window, window, || cancellations += 1);
        assert_eq!(cancellations, 0);
        cancel_lost_capture(window, ptr::null_mut(), || cancellations += 1);
        assert_eq!(cancellations, 1);
        cancel_lost_capture(window, ptr::from_mut(&mut other).cast(), || {
            cancellations += 1
        });
        assert_eq!(cancellations, 2);
    }

    #[test]
    fn only_real_key_presses_outside_copy_mode_interrupt_wheel_motion() {
        use ElementState::{Pressed, Released};
        assert!(key_interrupts_wheel(false, Pressed, false));
        assert!(!key_interrupts_wheel(false, Pressed, true));
        assert!(!key_interrupts_wheel(false, Released, false));
        assert!(!key_interrupts_wheel(true, Pressed, false));
    }
}
