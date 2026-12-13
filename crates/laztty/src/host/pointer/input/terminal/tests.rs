use super::*;
use crate::{config::KeyMap, host::pointer::mouse_pixels, palette::CommandPalette};
use MouseButton::{Left, Right};
use PointerInput::{Button, Move, Wheel};

const POINT_IN_PANE: POINT = POINT { x: 32, y: 20 };

fn policy(reporting: bool) -> MousePolicy {
    MousePolicy {
        mods: Modifiers::default(),
        modes: Modes {
            mouse_reporting: reporting,
            ..Modes::default()
        },
        report_aux: true,
    }
}

fn position(col: u16) -> (u16, u16, MousePixels) {
    (
        col,
        1,
        mouse_pixels((i64::from(col) * 10 + 2, 20), (10, 20)),
    )
}

#[test]
fn failed_reports_preserve_the_owner_and_last_motion_until_release_succeeds() {
    let mut pointer = PointerCapture::default();
    let mut events = Vec::new();
    for (input, col) in [
        (Button(Pressed, Right), 3),
        (Move, 6),
        (Button(Released, Right), 8),
    ] {
        let error = policy(true)
            .dispatch(
                input,
                &mut pointer,
                position(col),
                || 7,
                |event| {
                    events.push(event);
                    anyhow::bail!("write failed")
                },
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "write failed");
        assert_eq!(pointer.held_app_button(), Some(Right));
    }
    assert!(matches!(
        events.as_slice(),
        [
            MouseEvent::Press(Right),
            MouseEvent::Move(Some(Right)),
            MouseEvent::Release(Right)
        ]
    ));
    let held = pointer.take_app_button().unwrap();
    assert_eq!(
        (held.pane, held.col, held.row, held.pixels.x),
        (7, 6, 1, 62)
    );
    pointer.press_app_button(held);
    let result = policy(false)
        .dispatch(
            Button(Released, Right),
            &mut pointer,
            position(8),
            || panic!(),
            |event| {
                assert!(matches!(event, MouseEvent::Release(Right)));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(result, Local::None);
    assert!(!pointer.has_terminal_gesture());
}

#[test]
fn shift_drag_runs_alongside_an_application_button_and_keeps_its_release() {
    let mut pointer = PointerCapture::default();
    let mut mouse = policy(true);
    let mut events = Vec::new();
    let mut dispatch = |mouse: MousePolicy, pointer: &mut PointerCapture, input| {
        mouse
            .dispatch(
                input,
                pointer,
                position(3),
                || 7,
                |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .unwrap()
    };
    dispatch(mouse, &mut pointer, Button(Pressed, Right));
    mouse.mods.shift = true;
    assert_eq!(
        dispatch(mouse, &mut pointer, Button(Pressed, Left)),
        Local::StartSelection
    );
    pointer.start_selection_drag(POINT_IN_PANE);
    mouse.mods.shift = false;
    assert_eq!(
        dispatch(mouse, &mut pointer, Move),
        Local::Drag { release: false }
    );
    assert_eq!(
        dispatch(mouse, &mut pointer, Button(Released, Left)),
        Local::Drag { release: true }
    );
    assert_eq!(
        mouse.end_selection(&mut pointer, false, true, || panic!()),
        (DragScrollTransition::Unchanged, None)
    );
    assert_eq!(pointer.held_app_button(), Some(Right));
    mouse.mods.shift = true;
    dispatch(mouse, &mut pointer, Button(Released, Right));
    assert!(matches!(
        events.as_slice(),
        [MouseEvent::Press(Right), MouseEvent::Release(Right)]
    ));
    assert!(!pointer.has_terminal_gesture());
}

#[test]
fn ctrl_alt_click_copies_only_when_the_application_does_not_report_mouse_input() {
    let mut pointer = PointerCapture::default();
    let mut mouse = policy(false);
    mouse.mods.ctrl = true;
    mouse.mods.alt = true;
    let press = Button(Pressed, Left);
    assert_eq!(
        mouse
            .dispatch(press, &mut pointer, position(3), || panic!(), |_| panic!())
            .unwrap(),
        Local::CopyOutput
    );
    mouse.modes.mouse_reporting = true;
    assert_eq!(
        mouse
            .dispatch(
                press,
                &mut pointer,
                position(3),
                || 7,
                |event| {
                    assert!(matches!(event, MouseEvent::Press(Left)));
                    Ok(())
                }
            )
            .unwrap(),
        Local::None
    );
    assert_eq!(pointer.held_app_button(), Some(Left));
}

#[test]
fn overlays_consume_input_before_terminal_wheel_cancels_link() {
    let mut pointer = PointerCapture::default();
    pointer.start_selection_drag(POINT_IN_PANE);
    pointer.set_pressed_link(Some("held".into()));
    let mut overlay = ModalOverlay::default();
    let route = |overlay: &mut ModalOverlay, pointer: &mut PointerCapture, input| {
        foreground(overlay, pointer, input, (4, 3), (80, 24))
    };
    let _ = overlay.enter_copy_mode();
    assert!(matches!(
        route(&mut overlay, &mut pointer, Wheel(-2)),
        Foreground::Scroll(-6)
    ));
    assert!(matches!(
        route(&mut overlay, &mut pointer, Button(Pressed, Left)),
        Foreground::Consumed
    ));
    let _ = overlay.open_palette(CommandPalette::new(&KeyMap::default()));
    assert!(matches!(
        route(&mut overlay, &mut pointer, Wheel(-1)),
        Foreground::Palette(None)
    ));
    assert!(matches!(
        overlay.palette().unwrap().action(),
        Some(Action::SpawnTab)
    ));
    assert!(matches!(
        route(&mut overlay, &mut pointer, Button(Pressed, Left)),
        Foreground::Consumed
    ));
    assert!(overlay.is_active());
    assert!(matches!(
        route(&mut overlay, &mut pointer, Button(Released, Left)),
        Foreground::Palette(Some(Action::SpawnTab))
    ));
    assert!(!overlay.is_active());
    let held = pointer.take_pressed_link();
    assert_eq!(held.as_deref(), Some("held"));
    pointer.set_pressed_link(held);
    assert!(matches!(
        route(&mut overlay, &mut pointer, Wheel(-1)),
        Foreground::Wheel(-1)
    ));
    assert!(pointer.take_pressed_link().is_none());
}

#[test]
fn copied_selection_stops_auto_scroll_without_looking_up_the_link() {
    let mut pointer = PointerCapture::default();
    pointer.start_selection_drag(POINT_IN_PANE);
    pointer.set_pressed_link(Some("url".into()));
    pointer.set_drag_scroll(3);
    assert_eq!(
        policy(false).end_selection(&mut pointer, true, true, || panic!()),
        (DragScrollTransition::Stopped, None)
    );
    assert!(!pointer.is_dragging());
    for (current, expected) in [("url", Some("url")), ("changed", None)] {
        pointer.start_selection_drag(POINT_IN_PANE);
        pointer.set_pressed_link(Some("url".into()));
        let (_, open) =
            policy(false).end_selection(&mut pointer, false, true, || Some(current.into()));
        assert_eq!(open.as_deref(), expected);
    }
}

#[test]
fn auto_scroll_counts_partial_cells_beyond_the_visible_pane_and_caps_speed() {
    let speed = |y| drag_scroll(y, 30, 110, 20);
    assert_eq!(
        [-500, 9, 10, 29, 30, 109, 110, 129, 130, 600].map(speed),
        [20, 2, 1, 1, 0, 0, -1, -1, -2, -20]
    );
}
