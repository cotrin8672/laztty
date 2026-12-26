use laztty_terminal_api::{Key, Modes, Modifiers, MouseEvent};
use winit::event::MouseScrollDelta;

pub(crate) fn is_notched(delta: MouseScrollDelta) -> bool {
    matches!(delta, MouseScrollDelta::LineDelta(_, y)
        if y.is_finite() && y != 0. && y == y.trunc())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WheelMode {
    Zoom,
    Mouse,
    Alternate,
    History,
}

#[derive(Clone, Copy)]
pub(crate) enum WheelStep {
    Zoom(i32),
    Mouse { event: MouseEvent, count: u32 },
    Alternate { key: Key, count: u32 },
    HistoryTicks(i32),
}

pub(crate) fn wheel_mode(modes: Modes, mods: Modifiers, dragging: bool) -> WheelMode {
    if mods.shift || dragging {
        WheelMode::History
    } else if mods.ctrl && !mods.alt {
        WheelMode::Zoom
    } else if modes.mouse_reporting {
        WheelMode::Mouse
    } else if modes.alternate_screen && modes.alternate_scroll {
        WheelMode::Alternate
    } else {
        WheelMode::History
    }
}

pub(crate) fn wheel_lines_per_notch(mode: WheelMode, history: u16) -> u16 {
    if mode == WheelMode::History {
        history
    } else {
        1
    }
}

pub(crate) fn history_wheel_allowed(modes: Modes, mods: Modifiers, dragging: bool) -> bool {
    !modes.alternate_screen && wheel_mode(modes, mods, dragging) == WheelMode::History
}

fn wheel_event(ticks: i32) -> MouseEvent {
    if ticks > 0 {
        MouseEvent::WheelUp
    } else {
        MouseEvent::WheelDown
    }
}

fn wheel_key(ticks: i32) -> Key {
    if ticks > 0 { Key::Up } else { Key::Down }
}

pub(crate) fn wheel_rows(delta: MouseScrollDelta, cell_height: u32, lines_per_notch: u16) -> f64 {
    match delta {
        MouseScrollDelta::LineDelta(_, notches) => f64::from(notches) * f64::from(lines_per_notch),
        MouseScrollDelta::PixelDelta(pixels) => pixels.y / f64::from(cell_height.max(1)),
    }
}

pub(crate) fn wheel_ticks(remainder: &mut f64, rows: f64) -> i32 {
    *remainder += rows;
    // LineDelta uses f32, and pixel-to-cell division also introduces rounding.
    // Snap complete lines at that precision while retaining fractional steps.
    let nearest = remainder.round();
    if nearest != 0.
        && (*remainder - nearest).abs() <= f64::from(f32::EPSILON) * remainder.abs().max(1.)
    {
        *remainder = nearest;
    }
    let ticks = remainder.trunc() as i32;
    *remainder -= f64::from(ticks);
    ticks
}

pub(crate) fn classify_wheel_step(
    mode: WheelMode,
    ticks: i32,
    max_ticks: Option<u32>,
) -> Option<WheelStep> {
    if ticks == 0 {
        return None;
    }
    let steps = max_ticks.map_or(ticks.unsigned_abs(), |limit| {
        ticks.unsigned_abs().min(limit)
    });
    Some(match mode {
        WheelMode::Zoom => WheelStep::Zoom(ticks),
        WheelMode::Mouse => WheelStep::Mouse {
            event: wheel_event(ticks),
            count: steps,
        },
        WheelMode::Alternate => WheelStep::Alternate {
            key: wheel_key(ticks),
            count: steps.saturating_mul(3),
        },
        WheelMode::History => WheelStep::HistoryTicks(ticks),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    #[test]
    fn configured_wheel_scale_is_used_only_in_history() {
        for history in [1, 3, 9, 100] {
            assert_eq!(wheel_lines_per_notch(WheelMode::History, history), history);
            for mode in [WheelMode::Mouse, WheelMode::Alternate, WheelMode::Zoom] {
                assert_eq!(wheel_lines_per_notch(mode, history), 1);
            }
        }
    }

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

    #[test]
    fn wheel_mode_and_history_permission_respect_priority_and_alt_screen() {
        let reporting_alt = Modes {
            alternate_screen: true,
            alternate_scroll: true,
            mouse_reporting: true,
            ..Modes::default()
        };
        let alt_scroll = Modes {
            alternate_screen: true,
            alternate_scroll: true,
            mouse_reporting: false,
            ..Modes::default()
        };
        let plain = Modes::default();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::default()
        };

        assert_eq!(wheel_mode(reporting_alt, shift, false), WheelMode::History);
        assert_eq!(
            wheel_mode(reporting_alt, Modifiers::default(), true),
            WheelMode::History
        );
        assert_eq!(wheel_mode(reporting_alt, ctrl, false), WheelMode::Zoom);
        assert_eq!(wheel_mode(reporting_alt, ctrl_alt, false), WheelMode::Mouse);
        assert_eq!(
            wheel_mode(alt_scroll, Modifiers::default(), false),
            WheelMode::Alternate
        );
        assert_eq!(
            wheel_mode(plain, Modifiers::default(), false),
            WheelMode::History
        );

        assert!(history_wheel_allowed(plain, Modifiers::default(), false));
        assert!(!history_wheel_allowed(reporting_alt, shift, false));
        assert!(!history_wheel_allowed(plain, ctrl, false));
        assert!(!history_wheel_allowed(
            Modes {
                mouse_reporting: true,
                ..plain
            },
            Modifiers::default(),
            false
        ));
    }

    #[test]
    fn classify_wheel_step_formats_direction_counts_and_caps() {
        assert!(classify_wheel_step(WheelMode::Zoom, 0, None).is_none());
        assert!(matches!(
            classify_wheel_step(WheelMode::Zoom, -2, Some(32)),
            Some(WheelStep::Zoom(-2))
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::Mouse, 50, Some(32)),
            Some(WheelStep::Mouse {
                event: MouseEvent::WheelUp,
                count: 32,
            })
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::Mouse, -4, None),
            Some(WheelStep::Mouse {
                event: MouseEvent::WheelDown,
                count: 4,
            })
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::Alternate, 40, Some(32)),
            Some(WheelStep::Alternate {
                key: Key::Up,
                count: 96,
            })
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::Alternate, -2, None),
            Some(WheelStep::Alternate {
                key: Key::Down,
                count: 6,
            })
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::History, -3, Some(32)),
            Some(WheelStep::HistoryTicks(-3))
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::Zoom, 50, Some(32)),
            Some(WheelStep::Zoom(50))
        ));
        assert!(matches!(
            classify_wheel_step(WheelMode::History, -50, Some(32)),
            Some(WheelStep::HistoryTicks(-50))
        ));
    }
}
