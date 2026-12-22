use super::input::wheel_deltas;
use rune_window::event::MouseScrollDelta;

#[test]
fn webview_wheel_preserves_both_axes_and_partial_notches() {
    assert_eq!(
        wheel_deltas(MouseScrollDelta::LineDelta(0.25, -0.5)),
        (-30, -60)
    );
    let pixels = rune_window::dpi::PhysicalPosition::new(-7., 12.);
    assert_eq!(wheel_deltas(MouseScrollDelta::PixelDelta(pixels)), (7, 12));
}
