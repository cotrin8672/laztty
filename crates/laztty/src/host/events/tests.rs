use super::*;
use std::ptr;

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
    let mut overlay = ModalOverlay::default();
    assert!(key_interrupts_wheel(&overlay, Pressed, false));
    assert!(!key_interrupts_wheel(&overlay, Pressed, true));
    assert!(!key_interrupts_wheel(&overlay, Released, false));
    let _ = overlay.enter_copy_mode();
    assert!(!key_interrupts_wheel(&overlay, Pressed, false));
    overlay.exit_copy_mode(0x51);
    assert!(key_interrupts_wheel(&overlay, Pressed, false));
}
