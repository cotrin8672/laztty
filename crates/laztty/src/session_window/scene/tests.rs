use super::*;
use crate::{
    session_frame::{WireFrame, test_frame},
    session_wire::{DormantPane, PaneFrame, TabSummary},
};
use serde_json::json;

fn snapshot(layout: u64, title: &str) -> Snapshot {
    let panes = (0..2)
        .map(|index| {
            let mut frame = test_frame();
            frame.title = title.into();
            PaneFrame {
                id: index + 1,
                rect: [index as u16 * 3, 0, 3, 2],
                frame: WireFrame::from_frame(&frame, &mut {
                    laztty_terminal_api::MAX_FRAME_IMAGE_BYTES
                })
                .unwrap(),
                screen_revision: Some(1),
                history_rows: 30,
            }
        })
        .collect();
    Snapshot {
        revision: 1,
        layout_revision: layout,
        grid: (6, 2),
        active: 1,
        tab: 0,
        tabs: 1,
        labels: vec![TabSummary {
            directory: String::new(),
            program: String::new(),
            program_status: None,
            progress: None,
            ssh_host: None,
            id: None,
            title: None,
        }],
        panes,
        surfaces: Vec::new(),
        dormant: Vec::new(),
        scroll_ack: None,
        shell_events: Vec::new(),
    }
}

#[test]
fn selection_repaint_shares_only_the_matching_palette_and_snapshot() {
    let mut scene = Scene::decode(snapshot(1, "selected"), None).unwrap();
    let pane = &scene.panes[0];
    let mut palette = crate::config::Palette::default();
    let original = pane.frame.cells.clone();
    let mut expected = pane.frame.clone();
    color_frame_selection(&mut expected, &palette);
    let mut first = pane.paint_frame(&palette);
    let second = pane.paint_frame(&palette);
    assert!(std::sync::Arc::ptr_eq(&first.cells, &second.cells));
    assert!(!std::sync::Arc::ptr_eq(&original, &second.cells));
    assert_eq!(second.cells, expected.cells);
    assert_eq!(
        second.preceding.as_ref().unwrap().cells,
        expected.preceding.unwrap().cells
    );
    first.cells_mut()[0].text = "overlay".into();
    assert_eq!(pane.paint_frame(&palette).cells, second.cells);
    palette.selection_bg = Some(Rgb { r: 3, g: 4, b: 5 });
    assert_eq!(
        pane.paint_frame(&palette).cells[0].bg,
        palette.selection_bg.unwrap()
    );
    let next = Scene::decode(snapshot(1, "new"), Some(&mut scene)).unwrap();
    assert_eq!(next.panes[0].frame.cells, original);
    assert!(next.panes[0].selected.get().is_none());
}

#[test]
fn running_only_snapshot_omits_dormant_and_accepts_an_older_sender() {
    let mut snapshot = snapshot(1, "running");
    for pane in &mut snapshot.panes {
        pane.frame.omit_images();
    }
    let value = serde_json::to_value(snapshot).unwrap();
    assert!(value.get("dormant").is_none());
    let decoded: Snapshot = serde_json::from_value(value).unwrap();
    assert!(decoded.dormant.is_empty());
    assert_eq!(decoded.panes.len(), 2);
}

#[test]
fn dormant_click_excludes_the_divider_and_the_live_terminal() {
    let mut mixed = snapshot(9, "running");
    mixed.grid = (7, 2);
    mixed.panes.pop();
    mixed.dormant.push(DormantPane {
        state: DormantState::Waiting,
        id: 2,
        rect: [4, 0, 3, 2],
    });
    let scene = Scene::decode(mixed, None).unwrap();
    let body = laztty_render::GridPlacement {
        origin: (20, 10),
        viewport: (90, 50),
    };
    let hit = |x, y| scene.dormant_at(None, body, (10, 20), (x, y), true);
    assert_eq!(hit(49, 10), None);
    assert_eq!(hit(59, 10), None);
    assert_eq!(hit(60, 10), Some(PaneClick::Focus(2)));
    assert_eq!(hit(89, 49), Some(PaneClick::Focus(2)));
    assert_eq!(hit(90, 49), None);
    assert_eq!(hit(60, 50), None);
    assert!(scene.suppress_press(2, false, false));
    assert!(!scene.suppress_press(1, false, false));
    assert!(!scene.suppress_press(2, true, false));
    assert!(!scene.suppress_press(2, false, true));
}

#[test]
fn unchanged_layout_refreshes_markers_and_only_actionable_states_accept_active_clicks() {
    use DormantState::*;
    let palette = crate::config::Palette::default();
    let mut previous = None;
    for (state, title, action) in [
        (Waiting, "Waiting", None),
        (Starting, "Starting", None),
        (ResumePending, "Resume pending", Some("Click to review")),
        (PreparingShell, "Waiting for shell", Some("Click to cancel")),
        (
            Failed,
            "Failed to start shell",
            Some("Click to retry local shell"),
        ),
        (
            SshPlaceholder,
            "SSH not restored",
            Some("Click for a local shell"),
        ),
    ] {
        let mut next = snapshot(8, "");
        next.grid = (36, 5);
        next.panes.remove(0);
        next.panes[0].rect[0] = 33;
        next.dormant.push(DormantPane {
            id: 1,
            rect: [0, 0, 32, 5],
            state,
        });
        let mut scene = Scene::decode(next, previous.as_mut()).unwrap();
        assert_eq!(scene.active_title(), title);
        let frame = &scene.waiting_frames(&palette)[0].1;
        let text = frame
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>();
        assert!(text.contains(title));
        if let Some(action) = action {
            assert!(text.contains(action));
            if state == PreparingShell {
                assert!(text.contains("20s limit"));
            } else {
                assert!(text.contains("Or close this pane"));
            }
        }
        let body = laztty_render::GridPlacement {
            origin: (0, 0),
            viewport: (360, 100),
        };
        let hit = |scene: &Scene, primary| scene.dormant_at(None, body, (10, 20), (5, 5), primary);
        let click = || match state {
            ResumePending => PaneClick::Inspect(1),
            PreparingShell => PaneClick::CancelPreparation(1),
            _ => PaneClick::Focus(1),
        };
        assert_eq!(hit(&scene, true), action.map(|_| click()));
        assert_eq!(scene.reviewing(1, 8), state == ResumePending);
        assert!(!scene.reviewing(1, 7));
        assert_eq!(hit(&scene, false), None);
        scene.active = 2;
        assert!(!scene.reviewing(1, 8));
        assert_eq!(hit(&scene, true), Some(click()));
        assert_eq!(
            hit(&scene, false),
            action.is_none().then_some(PaneClick::Focus(1))
        );
        previous = Some(scene);
    }
}

#[test]
fn shell_preparation_keeps_the_cancel_action_visible_in_compact_panes() {
    for (w, h, expected) in [
        (1, 1, "X"),
        (4, 1, "Stop"),
        (6, 1, "Cancel"),
        (6, 2, "Wait\nCancel"),
        (15, 1, "Click to cancel"),
        (16, 2, "Waiting\nClick to cancel"),
        (17, 2, "Waiting for shell\nClick to cancel"),
        (29, 2, "Waiting for shell (20s limit)\nClick to cancel"),
        (34, 1, "Waiting for shell  Click to cancel"),
        (46, 1, "Waiting for shell (20s limit)  Click to cancel"),
    ] {
        let frame = waiting_frame(
            PaneRect::sized(w, h),
            DormantState::PreparingShell,
            WAITING_FG,
            WAITING_BG,
        );
        let text = frame
            .cells
            .chunks_exact(usize::from(w))
            .map(|row| {
                row.iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text, expected, "{w}x{h}");
    }
}

#[test]
fn pending_marker_fits_small_panes_without_wrapping() {
    for (w, h, expected) in [
        (0, 2, ""),
        (1, 1, "?"),
        (5, 1, "Click"),
        (7, 2, "PendingClick"),
        (14, 1, "Pending: click"),
    ] {
        let frame = waiting_frame(
            PaneRect::sized(w, h),
            DormantState::ResumePending,
            WAITING_FG,
            WAITING_BG,
        );
        let text: String = frame.cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(text, expected);
        assert!(frame.cursor.is_none() && frame.input_position.is_none());
    }
}

#[test]
fn waiting_is_display_only_and_can_become_a_terminal_in_a_mixed_scene() {
    let mut waiting = snapshot(8, "before");
    waiting.panes.clear();
    waiting.grid = (9, 3);
    waiting.dormant.push(DormantPane {
        state: DormantState::Waiting,
        id: 1,
        rect: [0, 0, 9, 3],
    });
    let mut scene = Scene::decode(waiting, None).unwrap();
    assert!(scene.panes.is_empty());
    assert!(scene.active_frame().is_none());
    assert_eq!(scene.active_title(), "Waiting");
    let palette = crate::config::Palette::default();
    let frame = &scene.waiting_frames(&palette)[0].1;
    let text = frame.cells[10..17]
        .iter()
        .map(|cell| cell.text.as_str())
        .collect::<String>();
    assert_eq!(text, "Waiting");
    assert_eq!(scene.chrome_foreground(&palette), frame.default_fg);
    assert!(frame.cursor.is_none() && frame.input_position.is_none());
    assert_eq!(frame.default_bg, WAITING_BG);
    let cells = frame.cells.clone();
    assert!(std::sync::Arc::ptr_eq(
        &cells,
        &scene.waiting_frames(&palette)[0].1.cells
    ));

    let mixed_snapshot = || {
        let mut mixed = snapshot(9, "mixed");
        let first = mixed.panes.remove(0);
        mixed.dormant.push(DormantPane {
            state: DormantState::Waiting,
            id: first.id,
            rect: first.rect,
        });
        mixed
    };
    let mut mixed = Scene::decode(mixed_snapshot(), Some(&mut scene)).unwrap();
    assert!(mixed.is_dormant(mixed.active));
    assert!(mixed.pane(1).is_none());
    assert_eq!(mixed.pane(2).unwrap().frame.title, "mixed");
    assert_eq!(mixed.placements().count(), 2);
    let frame = &mixed.waiting_frames(&palette)[0].1;
    assert_ne!(cells.as_ptr(), frame.cells.as_ptr());
    assert_eq!(
        frame
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>(),
        "Wai"
    );

    let cached = frame.cells.clone();
    let mut mixed = Scene::decode(mixed_snapshot(), Some(&mut mixed)).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &cached,
        &mixed.waiting_frames(&palette)[0].1.cells
    ));
    let live = Scene::decode(snapshot(10, "running"), Some(&mut mixed)).unwrap();
    assert_eq!(live.active_frame().unwrap().title, "running");
    assert_eq!(live.active_title(), "running");
    assert!(live.dormant.is_empty());
    assert!(live.waiting_frames(&palette).is_empty());
}

#[test]
fn waiting_chrome_ignores_color_changes_in_another_terminal() {
    let mut mixed = snapshot(9, "mixed");
    let pane = mixed.panes.remove(0);
    mixed.dormant.push(DormantPane {
        state: DormantState::Waiting,
        id: pane.id,
        rect: pane.rect,
    });
    let mut scene = Scene::decode(mixed, None).unwrap();
    let mut palette = crate::config::Palette::default();
    let waiting = scene.waiting_frames(&palette)[0].1.default_fg;
    let changed = Rgb { r: 255, g: 0, b: 0 };
    assert_ne!(changed, waiting);
    scene.panes[0].frame.default_fg = changed;
    assert_eq!(scene.chrome_foreground(&palette), waiting);
    scene.active = scene.panes[0].placement.id;
    assert_eq!(scene.chrome_foreground(&palette), changed);
    palette.foreground = Some(waiting);
    assert_eq!(scene.chrome_foreground(&palette), waiting);
}

#[test]
fn tiny_split_keeps_both_running_and_waiting_placements() {
    let palette = crate::config::Palette::default();
    for (running, rect) in [([0, 0, 2, 1], [2, 0, 0, 1]), ([0, 0, 2, 0], [0, 1, 2, 0])] {
        let mut tiny = snapshot(8, "tiny");
        tiny.grid = (2, 1);
        tiny.panes.truncate(1);
        tiny.panes[0].rect = running;
        tiny.dormant.push(DormantPane {
            id: 2,
            rect,
            state: DormantState::Waiting,
        });
        tiny.active = 2;
        let scene = Scene::decode(tiny, None).unwrap();
        assert_eq!(scene.pane(1).unwrap().placement.rect.h, running[3]);
        assert!(scene.waiting_frames(&palette)[0].1.cells.is_empty());
    }
}

#[test]
fn waiting_routes_focus_and_held_keys_but_no_direct_terminal_input() {
    use crate::session_wire::Physical;
    use laztty_terminal_api::KeyAction;
    let physical = |action| Input::Physical {
        event: Physical {
            key: 1,
            action,
            modifiers: Default::default(),
            consumed_modifiers: Default::default(),
            unshifted: None,
            text: None,
            composing: false,
            legacy_interrupt: false,
        },
        legacy: None,
        mods: Default::default(),
    };
    let mut mixed = snapshot(8, "live");
    let pane = mixed.panes.pop().unwrap();
    mixed.dormant.push(DormantPane {
        state: DormantState::Waiting,
        id: pane.id,
        rect: pane.rect,
    });
    let scene = Scene::decode(mixed, None).unwrap();
    for input in [
        Input::Focus(true),
        Input::Focus(false),
        physical(KeyAction::Repeat),
        physical(KeyAction::Release),
    ] {
        assert!(scene.routes_input(2, false, &input));
    }
    for input in [physical(KeyAction::Press), Input::Text("a".into())] {
        assert!(!scene.routes_input(2, false, &input));
        assert!(scene.routes_input(2, true, &input));
        assert!(scene.routes_input(1, false, &input));
    }
}

#[test]
fn invalid_waiting_placements_cannot_consume_cached_terminal_cells() {
    let mut previous = Scene::decode(snapshot(8, "before"), None).unwrap();
    let cells = previous.panes[0].frame.cells.as_ptr();
    for (id, rect) in [
        (1, [3, 0, 3, 2]),
        (2, [4, 0, 3, 2]),
        (2, [3, u16::MAX, 0, 2]),
    ] {
        let mut invalid = snapshot(8, "invalid");
        invalid.panes.pop();
        invalid.dormant.push(DormantPane {
            id,
            rect,
            state: DormantState::Waiting,
        });
        assert!(Scene::decode(invalid, Some(&mut previous)).is_err());
    }
    let mut oversized = snapshot(8, "oversized");
    oversized.grid = (1000, 1000);
    oversized.dormant.push(DormantPane {
        state: DormantState::Waiting,
        id: 3,
        rect: [0, 0, 1000, 1000],
    });
    assert_eq!(
        Scene::decode(oversized, Some(&mut previous))
            .err()
            .unwrap()
            .to_string(),
        "session frame exceeds the cell limit"
    );
    let next = Scene::decode(snapshot(8, "after"), Some(&mut previous)).unwrap();
    assert_eq!(next.panes[0].frame.cells.as_ptr(), cells);
}

#[test]
fn retains_previous_scene_on_error_and_moves_equal_cell_buffers_on_success() {
    let mut previous = Scene::decode(snapshot(8, "before"), None).unwrap();
    let old = &previous.panes[0].frame;
    let viewport = old.cells.as_ptr();
    let leading = old.preceding.as_ref().unwrap().cells.as_ptr();

    let mut invalid = snapshot(8, "invalid");
    invalid.panes[1].frame.omit_images();
    let mut wire = serde_json::to_value(&invalid.panes[1].frame).unwrap();
    wire["cells"]["dictionary"][0][3] = json!(128);
    invalid.panes[1].frame = serde_json::from_value(wire).unwrap();
    assert_eq!(
        Scene::decode(invalid, Some(&mut previous))
            .err()
            .unwrap()
            .to_string(),
        "invalid terminal cell flags"
    );
    assert_eq!(previous.panes[0].frame.cells.as_ptr(), viewport);
    assert_eq!(
        previous.panes[0]
            .frame
            .preceding
            .as_ref()
            .unwrap()
            .cells
            .as_ptr(),
        leading
    );

    let mut next = snapshot(8, "after");
    let mut first = test_frame();
    first.title = "new metadata".into();
    first.selection.clear();
    first.cursor = None;
    first.scroll_fraction = 0.75;
    next.panes[0].frame =
        WireFrame::from_frame(&first, &mut { laztty_terminal_api::MAX_FRAME_IMAGE_BYTES }).unwrap();
    let mut next = Scene::decode(next, Some(&mut previous)).unwrap();
    let frame = &next.panes[0].frame;
    assert_eq!(frame.cells.as_ptr(), viewport);
    assert_eq!(frame.preceding.as_ref().unwrap().cells.as_ptr(), leading);
    assert_eq!(frame.title, "new metadata");
    assert_eq!(frame.scroll_fraction, 0.75);
    assert!(frame.cursor.is_none());
    assert!(frame.selection.is_empty());
    assert!(previous.panes[0].frame.cells.is_empty());

    let split = Scene::decode(snapshot(9, "layout"), Some(&mut next)).unwrap();
    assert_eq!(next.panes[0].frame.cells.as_ptr(), viewport);
    assert_ne!(split.panes[0].frame.cells.as_ptr(), viewport);
}
