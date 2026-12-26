use super::super::split_motion::PanePixels;
use super::*;
use crate::wheel_curve::{wheel_rows, wheel_ticks};
use laztty_render::GridPlacement;
use laztty_session::{PanePlacement, PaneRect};
use winit::event::MouseScrollDelta;

#[test]
fn auto_scroll_counts_partial_cells_beyond_the_visible_pane_and_caps_speed() {
    let speed = |y| drag_scroll(y, 30, 110, 20);
    assert_eq!(
        [-500, 9, 10, 29, 30, 109, 110, 129, 130, 600].map(speed),
        [20, 2, 1, 1, 0, 0, -1, -1, -2, -20]
    );
}

#[test]
fn split_source_is_focusable_but_its_pre_reflow_cells_are_not_live_input() {
    use super::super::split_motion::{SplitAnimation, tests::fixture_frame};
    let body = GridPlacement {
        origin: (0, 0),
        viewport: (150, 80),
    };
    let cell = (10, 20);
    let pane = |id, x, w| PanePlacement {
        id,
        rect: PaneRect { x, y: 0, w, h: 4 },
    };
    let before = [pane(1, 0, 15)];
    let after = [pane(1, 0, 7), pane(2, 8, 7)];
    let motion = SplitAnimation::new(&before, &after, body, cell, None, |_| {
        Some(fixture_frame(15, 4))
    })
    .unwrap();
    let shown = motion.sample(0.5);
    assert_eq!(shown.retained_source_at((10, 20)), Some(1)); // inside the final grid, too
    assert_eq!(shown.retained_source_at((90, 20)), Some(1));
    assert_eq!(
        PanePixels::live_terminal(Some(&shown), after[0], body, cell),
        None
    );
    assert_eq!(shown.retained_source_at((120, 20)), None);
    let live = PanePixels::live_terminal(Some(&shown), after[1], body, cell).unwrap();
    assert_eq!(live.origin, (115, 0));
    assert!(live.contains((120, 20)));
    assert!(!live.contains((90, 20)));
    assert!(
        PanePixels::live_terminal(None, after[0], body, cell)
            .unwrap()
            .contains((10, 20))
    );
}

#[test]
fn history_wheel_maps_physical_pixels_and_partial_notches() {
    let pixels = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., 7.));
    let fraction = wheel_rows(pixels, 20, 3);
    assert_eq!(wheel_rows(pixels, 20, 9), fraction);
    assert_eq!(wheel_rows(MouseScrollDelta::LineDelta(0., 1.), 20, 9), 9.);
    assert_eq!(fraction_pixels(fraction, 20), 7);
    assert_eq!(shifted_row(0, 20, 7), -1);
    assert_eq!(shifted_row(6, 20, 7), -1);
    assert_eq!(shifted_row(7, 20, 7), 0);
    assert_eq!(shifted_row(27, 20, 7), 1);
    assert_eq!(wheel_rows(MouseScrollDelta::LineDelta(0., 1.), 20, 3), 3.);
    assert_eq!(
        wheel_rows(MouseScrollDelta::LineDelta(0., -0.25), 20, 3),
        -0.75
    );
}

#[test]
fn fractional_lines_and_physical_pixels_keep_their_remainder() {
    let mut remainder = 0.;
    let lines = |y| wheel_rows(MouseScrollDelta::LineDelta(0., y), 20, 1);
    assert_eq!(wheel_ticks(&mut remainder, lines(0.5)), 0);
    assert_eq!(wheel_ticks(&mut remainder, lines(0.5)), 1);
    assert_eq!(wheel_ticks(&mut remainder, lines(19. / 120.)), 0);
    assert_eq!(wheel_ticks(&mut remainder, lines(101. / 120.)), 1);
    let pixel = |y| {
        wheel_rows(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., y)),
            20,
            1,
        )
    };
    assert_eq!(wheel_ticks(&mut remainder, pixel(-7.)), 0);
    assert_eq!(wheel_ticks(&mut remainder, pixel(-14.)), -1);
    assert!((remainder + 0.05).abs() < 1e-12);
    assert_eq!(wheel_ticks(&mut remainder, pixel(-19.)), -1);
    assert!(remainder.abs() < 1e-12);
}
