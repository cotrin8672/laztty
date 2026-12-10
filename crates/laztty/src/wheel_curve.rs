pub(crate) use laztty_geometry::WheelCurve;
use winit::event::MouseScrollDelta;

pub(crate) fn is_notched(delta: MouseScrollDelta) -> bool {
    matches!(delta, MouseScrollDelta::LineDelta(_, y)
        if y.is_finite() && y != 0. && y == y.trunc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    #[test]
    fn integral_vertical_line_delta_is_the_only_animated_input() {
        assert!(is_notched(MouseScrollDelta::LineDelta(0., 1.)));
        assert!(is_notched(MouseScrollDelta::LineDelta(0., -2.)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(0., 0.5)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(1., 0.)));
        assert!(!is_notched(MouseScrollDelta::LineDelta(0., f32::INFINITY)));
        assert!(!is_notched(MouseScrollDelta::PixelDelta(
            PhysicalPosition::new(0., 3.)
        )));
    }
}
