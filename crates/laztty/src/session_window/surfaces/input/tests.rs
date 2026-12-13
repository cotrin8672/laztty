use super::*;
use crate::{surface_host::Frame, webview::Placement};
use laztty_surface::CellSize;
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;

#[test]
fn pane_switch_drops_the_old_capture_but_preserves_a_click_that_selected_the_new_pane() {
    let mut s = Surfaces {
        focused: Some((1, 7)),
        hover: Some((1, 7)),
        buttons: 1,
        composing: true,
        ..Default::default()
    };
    s.pane_changed(Some(1));
    assert_eq!(s.focused, Some((1, 7)));
    assert_eq!(s.hover, s.focused);
    assert_eq!(s.buttons, 1);
    assert!(s.composing);
    s.pane_changed(Some(2));
    assert_eq!(s.focused, None);
    assert_eq!(s.hover, None);
    assert!(!s.composing);
    assert_eq!(s.buttons, 0);
    assert!(s.cancel_drag().next().is_none());
}

fn target(id: Id, form: bool) -> Target {
    Target {
        id,
        form,
        size: (200, 120),
        caret: None,
        focused: false,
        placement: Placement {
            bounds: RECT {
                left: 10,
                top: -20,
                right: 110,
                bottom: 40,
            },
            clip: RECT {
                left: 0,
                top: 20,
                right: 90,
                bottom: 60,
            },
        },
    }
}

#[test]
fn clipped_shared_view_uses_full_origin_and_scales_into_host_pixels() {
    let target = target((1, 5), true);
    let hit = target.point(POINT { x: 60, y: 10 }, false).unwrap();
    assert_eq!((hit.x, hit.y), (100, 60));
    let clipped = POINT { x: 105, y: 20 };
    assert!(target.point(clipped, false).is_none());
    assert_eq!(target.point(clipped, true).unwrap().x, 190);
}

#[test]
fn form_and_socket_project_separate_anchors_and_preserve_alpha() {
    use super::super::Scene;
    use crate::{
        session_frame::WireFrame,
        session_wire::{PaneFrame, Snapshot, TabSummary},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut pixels = Vec::new();
    let mut writer = png::Encoder::new(&mut pixels, 1, 1);
    writer.set_color(png::ColorType::Rgba);
    writer
        .write_header()
        .unwrap()
        .write_image_data(&[55, 44, 33, 22])
        .unwrap();
    let wire = |id, instance| crate::session_wire::Surface {
        reuse_png: false,
        pane: 1,
        id,
        instance,
        interactive: true,
        focused: false,
        size: CellSize { rows: 2, cols: 3 },
        frame: Frame {
            width: 1,
            height: 1,
            png: STANDARD.encode(&pixels),
            caret: None,
        },
    };
    let mut broken = wire(3, None);
    broken.frame.png = "not a PNG".into();
    let instance = "abcd".repeat(8);
    let mut frame = crate::session_frame::test_frame();
    frame.webviews = vec![laztty_core::WebviewPlacement {
        id: instance.clone(),
        row: -1,
        col: 2,
        rows: 2,
        cols: 3,
    }];
    frame.inline_anchor = Some(laztty_core::InlineAnchor::Positioned { row: 1, col: 0 });
    frame.images.clear();
    let snapshot = Snapshot {
        revision: 1,
        layout_revision: 1,
        grid: (3, 2),
        active: 1,
        tab: 0,
        tabs: 1,
        labels: vec![TabSummary {
            directory: String::new(),
            program: String::new(),
            program_status: None,
            progress: None,
            ssh_host: None,
        }],
        panes: vec![PaneFrame {
            id: 1,
            rect: [0, 0, 3, 2],
            frame: WireFrame::from_frame(&frame, &mut { laztty_core::MAX_FRAME_IMAGE_BYTES })
                .unwrap(),
            screen_revision: Some(1),
            history_rows: 0,
        }],
        surfaces: vec![wire(1, None), broken, wire(2, Some(instance))],
        dormant: Vec::new(),
        scroll_ack: None,
        shell_events: Vec::new(),
    };
    let scene = Scene::decode(snapshot, None).unwrap();
    let targets = |owner| {
        scene.surface_targets(
            owner,
            None,
            &Default::default(),
            (8, 16),
            laztty_render::GridPlacement {
                origin: (0, 0),
                viewport: (24, 32),
            },
            0,
        )
    };
    assert!(targets(false).is_empty());
    let local = targets(true);
    assert_eq!(
        local.iter().map(|target| target.id).collect::<Vec<_>>(),
        [(1, 2), (1, 1)]
    );
    for doc in &scene.surfaces {
        doc.append(&mut frame, (8, 16));
    }
    assert_eq!(frame.images.len(), 2);
    assert_eq!(frame.images[0].row, -1);
    assert_eq!(frame.images[0].size, [24, 32]);
    assert_eq!(frame.images[1].row, 1);
    assert_eq!(&*frame.images[1].image.rgba, &[55, 44, 33, 22]);
}

#[test]
fn captured_drag_stays_on_the_pressed_surface_until_cancel() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_RBUTTONUP,
    };
    let back = (1, 5);
    let front = (1, 6);
    let mut overlay = target(front, true);
    overlay.placement.clip.left = 40;
    let mut s = Surfaces {
        targets: vec![target(back, false), overlay],
        ..Default::default()
    };
    let point = POINT { x: 60, y: 10 };
    assert_eq!(s.target(point, true, || false).unwrap().0.id, front);
    assert!(s.target(point, true, || true).is_none());
    assert!(
        s.mouse(
            point,
            Some((ElementState::Released, MouseButton::Left)),
            Default::default()
        )
        .is_none()
    );

    let press = |button| Some((ElementState::Pressed, button));
    let (hit, click) = s.target(POINT { x: 49, y: 10 }, true, || false).unwrap();
    assert_eq!(hit.id, back);
    assert!(matches!(s.focus(Some(hit.id)).next(), Some((id, Input::Focus(true))) if id == back));
    s.hover = Some(hit.id);
    assert!(matches!(
        s.mouse(click, press(MouseButton::Left), Default::default()),
        Some(Input::Mouse {
            kind: WM_LBUTTONDOWN,
            keys: 1,
            x: 78,
            y: 60,
            ..
        })
    ));
    assert_eq!(s.target(point, true, || false).unwrap().0.id, back);
    assert!(s.target(point, false, || false).is_none());
    assert!(matches!(
        s.mouse(click, press(MouseButton::Middle), Default::default()),
        Some(Input::Mouse { keys: 17, .. })
    ));
    let release = Some((ElementState::Released, MouseButton::Middle));
    assert!(matches!(
        s.mouse(click, release, Default::default()),
        Some(Input::Mouse {
            kind: WM_MBUTTONUP,
            keys: 1,
            ..
        })
    ));
    let (drag, local) = s.target(POINT { x: 5, y: 45 }, true, || true).unwrap();
    assert_eq!(drag.id, back);
    assert!(matches!(
        s.mouse(local, None, Default::default()),
        Some(Input::Mouse {
            kind: WM_MOUSEMOVE,
            x: -10,
            y: 130,
            keys: 1,
            ..
        })
    ));
    assert!(matches!(
        s.mouse(local, press(MouseButton::Right), Default::default()),
        Some(Input::Mouse { keys: 3, .. })
    ));
    let mut events = s.cancel_drag();
    for (kind, keys) in [(WM_LBUTTONUP, 2), (WM_RBUTTONUP, 0), (WM_MOUSELEAVE, 0)] {
        let Some((
            id,
            Input::Mouse {
                kind: actual,
                keys: remaining,
                x,
                y,
                ..
            },
        )) = events.next()
        else {
            panic!("missing event {kind}")
        };
        assert_eq!((id, actual, remaining), (back, kind, keys));
        if kind != WM_MOUSELEAVE {
            assert_eq!((x, y), (-1, -1));
        }
    }
    assert!(events.next().is_none());
    assert!(s.cancel_drag().next().is_none());
    assert_eq!(s.target(point, true, || false).unwrap().0.id, front);
}

#[test]
fn wheel_preserves_signed_axes_and_modifiers_without_stealing_focus() {
    let s = Surfaces {
        focused: Some((1, 2)),
        targets: vec![target((1, 3), true)],
        ..Default::default()
    };
    let (hit, local) = s.target(POINT { x: 60, y: 10 }, true, || false).unwrap();
    assert_eq!(hit.id, (1, 3));
    let mods = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let events = |x, y| {
        s.wheel(MouseScrollDelta::LineDelta(x, y), local, mods)
            .map(|event| {
                let Input::Mouse {
                    kind,
                    keys,
                    data,
                    x,
                    y,
                } = event
                else {
                    panic!("expected wheel")
                };
                (kind, keys, data as i32, x, y)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        events(1.0, 0.5),
        [
            (WM_MOUSEHWHEEL, 8, -120, 100, 60),
            (WM_MOUSEWHEEL, 8, 60, 100, 60)
        ]
    );
    assert_eq!(events(0.0, -1.0), [(WM_MOUSEWHEEL, 8, -120, 100, 60)]);
    assert_eq!(s.focused, Some((1, 2)));
}

#[test]
fn focus_change_clears_preedit_before_blur_and_escape_only_cancels_forms() {
    let form = (1, 5);
    let socket = (2, 5);
    let mut s = Surfaces {
        targets: vec![target(form, true), target(socket, false)],
        focused: Some(form),
        ..Default::default()
    };
    assert!(s.ime(&Ime::Enabled).is_none());
    assert!(
        matches!(s.ime(&Ime::Preedit("あ".into(), None)), Some(Input::Preedit(text)) if text == "あ")
    );
    assert!(s.focus(Some(form)).next().is_none());
    assert!(
        s.key(form, 27, Default::default(), None, 1)
            .next()
            .is_none()
    );
    assert_eq!(s.focused, Some(form));
    let mut changes = s.focus(Some(socket));
    assert!(
        matches!(changes.next(), Some((id, Input::Preedit(text))) if id == form && text.is_empty())
    );
    assert!(matches!(changes.next(), Some((id, Input::Focus(false))) if id == form));
    assert!(matches!(changes.next(), Some((id, Input::Focus(true))) if id == socket));
    assert!(changes.next().is_none());
    let escape = s
        .key(socket, 27, Default::default(), Some("\x1b"), 1)
        .collect::<Vec<_>>();
    assert!(matches!(escape.as_slice(), [
            Input::Key { vk: 27, down: true, text, .. },
            Input::Key { vk: 27, down: false, .. }
        ] if text.is_empty()));
    assert_eq!(s.focused, Some(socket));
    assert_eq!(s.focus(Some(form)).count(), 2);
    assert!(matches!(
        s.key(form, 27, Default::default(), None, 2)
            .collect::<Vec<_>>()
            .as_slice(),
        [Input::Cancel]
    ));
    assert!(s.focused.is_none());
}

#[test]
fn ime_commit_and_disable_resume_repeated_key_pairs() {
    let id = (1, 5);
    let mut s = Surfaces {
        focused: Some(id),
        ..Default::default()
    };
    assert!(s.ime(&Ime::Enabled).is_none());
    assert!(
        matches!(s.ime(&Ime::Commit("確定".into())), Some(Input::Commit(text)) if text == "確定")
    );
    assert!(
        s.key(id, 13, Default::default(), Some("\r"), 1)
            .next()
            .is_none()
    );
    assert!(matches!(s.ime(&Ime::Disabled), Some(Input::Preedit(text)) if text.is_empty()));
    let mods = KeyModifiers {
        shift: true,
        ctrl: true,
        ..Default::default()
    };
    let mut events = s.key(id, 13, mods, Some("\r"), 2);
    for pressed in [true, false, true, false] {
        assert!(
            matches!(events.next(), Some(Input::Key { down, vk: 13, modifiers: 10, text }) if down == pressed && text == "\r")
        );
    }
    assert!(events.next().is_none());
}
