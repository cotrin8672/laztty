use super::*;
use crate::{Screen, Size};

const THIRD: &str = "cccccccccccccccccccccccccccccccc";
const FOURTH: &str = "dddddddddddddddddddddddddddddddd";
const AT: AnchorKind = AnchorKind::Active { col: 0, row: 0 };
const FIXED: AnchorKind = AnchorKind::Viewport { col: 3, row: 2 };

fn pane() -> TerminalSession {
    let term = TerminalSession::test_session(
        || Screen::new(Size::new(8, 6).unwrap()).unwrap(),
        |_| {},
        crossbeam_channel::never(),
        std::sync::mpsc::channel().0,
    );
    term.set_cell_size(10, 10);
    for id in [INSTANCE, OTHER, THIRD, FOURTH] {
        assert!(term.register_webview(id));
    }
    term
}

fn relative(parent: &str, col: i16, row: i16) -> AnchorKind {
    AnchorKind::Relative(RelativeTo {
        parent: InlineTicket::parse(parent.as_bytes()).unwrap(),
        col,
        row,
    })
}

fn evicted(id: &str) -> WebviewChange {
    WebviewChange::Evicted {
        instances: vec![id.to_owned()],
    }
}

fn mount(term: &TerminalSession, id: &str, kind: AnchorKind) {
    term.mount_webview_with(id, kind, 1, 1, SurfaceLayout::default())
        .unwrap();
}

fn pair(term: &TerminalSession, kind: AnchorKind) {
    mount(term, INSTANCE, kind);
    mount(term, OTHER, relative(INSTANCE, 1, 1));
    term.take_webview_changes();
}

fn resize(term: &TerminalSession, cols: u16, rows: u16) {
    term.worker.update(false, move |s| {
        s.ghostty.resize(Size::new(cols, rows).unwrap()).unwrap();
        ((), true)
    });
}

#[test]
fn default_layout_and_signed_origins_survive_json() {
    let original = serde_json::json!({"id": INSTANCE, "col":2,"row":1,"rows":3,"cols":4});
    let legacy: WebviewPlacement = serde_json::from_value(original).unwrap();
    assert_eq!(legacy, placement(INSTANCE, 2, 1, 4, 3));
    assert_eq!(legacy.zindex, -1);
    let extended = WebviewPlacement {
        col: -8,
        row: -7,
        zindex: i32::MAX,
        offset_x: u16::MAX,
        offset_y: 9,
        parent_offset_x: 1,
        parent_offset_y: 2,
        viewport_fixed: true,
        interactive: Some(false),
        ..legacy
    };
    let bytes = serde_json::to_vec(&extended).unwrap();
    assert_eq!(
        serde_json::from_slice::<WebviewPlacement>(&bytes).unwrap(),
        extended
    );
}

#[test]
fn remount_validates_the_entire_relationship_before_changing_rank_or_children() {
    use WebviewError::*;
    let term = pane();
    pair(&term, FIXED);
    mount(&term, THIRD, AT);
    let original = term.webview_placements();
    term.take_webview_changes();
    for (id, kind, error) in [
        (INSTANCE, relative(INSTANCE, 0, 0), NestedParent),
        (INSTANCE, relative(THIRD, 0, 0), NestedParent),
        (THIRD, relative(OTHER, 0, 0), NestedParent),
        (THIRD, relative(FOURTH, 0, 0), UnknownParent),
        (
            INSTANCE,
            AnchorKind::Active { col: 8, row: 0 },
            InvalidRequest,
        ),
        (
            INSTANCE,
            AnchorKind::Active { col: 0, row: 6 },
            InvalidRequest,
        ),
    ] {
        assert_eq!(
            term.mount_webview_with(id, kind, 1, 1, Default::default()),
            Err(error)
        );
        assert_eq!(term.webview_placements(), original);
    }
    assert_eq!(
        term.mount_webview_with(INSTANCE, AT, 401, 1, Default::default()),
        Err(SizeOutOfRange)
    );
    let patch = SurfaceUpdate {
        zindex: Some(4),
        ..Default::default()
    };
    assert_eq!(
        term.update_webview(INSTANCE, Default::default()),
        Err(InvalidRequest)
    );
    assert_eq!(term.update_webview(FOURTH, patch), Err(NotMounted));
    assert_eq!(term.update_webview("bad", patch), Err(MalformedInstance));
    assert!(term.remove_webview(FOURTH));
    assert_eq!(term.update_webview(FOURTH, patch), Err(UnknownInstance));
    assert_eq!(
        term.mount_webview_with(FOURTH, AT, 1, 1, Default::default()),
        Err(UnknownInstance)
    );
    assert!(term.take_webview_changes().is_empty());

    // The newer root appears later in mount order and is fully clipped.
    term.mount_webview_with(
        INSTANCE,
        AnchorKind::Viewport { col: 8, row: 6 },
        1,
        1,
        SurfaceLayout {
            offset: (3, 4),
            ..Default::default()
        },
    )
    .unwrap();
    mount(&term, OTHER, relative(INSTANCE, -2, -3));
    let views = term.webview_placements();
    assert_eq!(views.len(), 2);
    let child = &views[1];
    assert_eq!(
        (
            &*child.id,
            child.col,
            child.row,
            child.parent_offset_x,
            child.parent_offset_y
        ),
        (OTHER, 6, 3, 3, 4)
    );
    assert!(child.viewport_fixed);
    assert_eq!(term.webview_state(INSTANCE), WebviewState::Hidden);
    assert_eq!(term.webview_state(OTHER), WebviewState::Visible);
}

#[test]
fn update_preserves_order_and_pin_and_legacy_mounts_reset_layout() {
    let term = pane();
    let layout = SurfaceLayout {
        offset: (13, 14),
        zindex: 8,
        interactive: Some(false),
    };
    term.mount_webview_with(INSTANCE, AT, 2, 1, layout).unwrap();
    mount(&term, OTHER, relative(INSTANCE, 2, 0));
    term.take_webview_changes();
    let start = term.webview_placements();
    assert_eq!(start[0].id, OTHER);
    assert_eq!(
        (start[0].parent_offset_x, start[0].parent_offset_y),
        (13, 14)
    );
    term.test_write(b"\x1b[?2026h");
    let patch = SurfaceUpdate {
        zindex: Some(-1),
        interactive: Some(true),
        offset: None,
    };
    term.update_webview(INSTANCE, patch).unwrap();
    assert_eq!(term.webview_placements(), start);
    assert_eq!(
        term.take_webview_state(),
        (vec![], vec![(INSTANCE.to_owned(), false)])
    );
    term.test_write(b"\x1b[?2026l");
    assert_eq!(
        term.take_webview_state(),
        (vec![], vec![(INSTANCE.to_owned(), true)])
    );
    let views = term.webview_placements();
    assert_eq!(views[0].id, INSTANCE);
    assert_eq!(
        (views[0].cols, views[0].offset_x, views[0].offset_y),
        (2, 13, 14)
    );
    term.update_webview(INSTANCE, patch).unwrap();
    assert_eq!(term.webview_placements(), views);
    term.update_webview(
        INSTANCE,
        SurfaceUpdate {
            offset: Some((4, 2)),
            ..Default::default()
        },
    )
    .unwrap();
    let updated = term.webview_placements();
    assert_eq!(
        (updated[1].parent_offset_x, updated[1].parent_offset_y),
        (4, 2)
    );
    assert_eq!(updated[0].interactive, Some(true));
    assert!(term.take_webview_changes().is_empty());

    for apc in [false, true] {
        term.mount_webview_with(INSTANCE, FIXED, 1, 1, layout)
            .unwrap();
        if apc {
            term.test_write(format!("\x1b[3;2H\x1b_Omount;n={INSTANCE},r=1,c=1\x1b\\").as_bytes());
        } else {
            term.mount_webview(INSTANCE, 1, 2, 1, 1).unwrap();
        }
        assert_eq!(
            term.webview_placements(),
            [
                placement(OTHER, 3, 2, 1, 1),
                placement(INSTANCE, 1, 2, 1, 1)
            ]
        );
        assert!(term.take_webview_state().1.is_empty());
    }
}

#[test]
fn fixed_and_scrolling_families_resolve_against_each_attachment_and_reflow() {
    let term = pane();
    term.test_write(b"0123456789abcdef");
    pair(&term, AnchorKind::Active { col: 3, row: 1 });
    mount(&term, THIRD, FIXED);
    mount(&term, FOURTH, relative(THIRD, 1, 1));
    term.test_write(b"\x1b[?1049h");
    assert!(term.webview_placements().is_empty());
    resize(&term, 6, 6);
    term.test_write(b"\x1b[?1049l");
    let views = term.webview_placements();
    assert_eq!((views[0].col, views[0].row), (5, 1));
    assert_eq!(term.webview_state(OTHER), WebviewState::Hidden);
    resize(&term, 8, 6);
    let expected = term.webview_placements();
    assert_eq!((expected[1].col, expected[1].row), (4, 2));
    term.test_write(b"\x1b[6;1H");
    term.test_write(&b"\r\n".repeat(101));
    assert!(term.scroll_attachment_for_frame(1, 100.5, false));
    let (history, _) = term.frame_for_attachment(1, true);
    let (live, _) = term.frame_for_attachment(2, true);
    assert_eq!(history.scroll_fraction, 0.5);
    assert_eq!((history.webviews[0].row, history.webviews[1].row), (0, 1));
    assert_eq!(live.webviews, expected[2..]);
    assert_eq!(history.webviews[2..], live.webviews);
    assert!(live.webviews.iter().all(|v| v.viewport_fixed));
    term.test_write(b"\x1b[?2026h");
    term.update_webview(
        THIRD,
        SurfaceUpdate {
            interactive: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        term.frame_for_attachment(1, true).0.webviews,
        history.webviews
    );
    term.test_write(b"\x1b[?2026l");
    assert_eq!(
        term.frame_for_attachment(1, true).0.webviews[2].interactive,
        Some(false)
    );
    term.clear_scrollback();
    assert_eq!(term.take_webview_changes().last(), Some(&evicted(INSTANCE)));
    assert_eq!(term.webview_state(OTHER), WebviewState::Unplaced);
}

#[test]
fn candidate_margins_are_per_axis_and_only_pinned_roots_scroll() {
    let term = pane();
    term.test_write(b"\x1b[6;1H\r\n");
    let layout = SurfaceLayout {
        offset: (6, 9),
        ..Default::default()
    };
    term.mount_webview_with(INSTANCE, AT, 1, 1, layout).unwrap();
    term.mount_webview_with(
        OTHER,
        relative(INSTANCE, -1, -3),
        1,
        1,
        SurfaceLayout {
            offset: (0, 9),
            ..Default::default()
        },
    )
    .unwrap();
    term.mount_webview_with(THIRD, AnchorKind::Viewport { row: 0, col: 0 }, 1, 1, layout)
        .unwrap();
    term.mount_webview_with(FOURTH, relative(THIRD, -1, -3), 1, 1, layout)
        .unwrap();
    term.scroll_precise(0.2);
    let views = term.webview_placements_with_overscan(true);
    assert_eq!(views.len(), 3);
    let child = &views[1];
    assert_eq!((child.col, child.row), (-1, -3));
    assert_eq!(term.webview_state(OTHER), WebviewState::Hidden);
    term.scroll_precise(0.1);
    assert_eq!(term.webview_state(OTHER), WebviewState::Visible);
    assert_eq!(term.webview_placements().len(), 2);
    term.test_write(b"\x1b[?2026h");
    assert_eq!(term.webview_placements_with_overscan(true), views);
    assert_eq!(term.webview_placements().len(), 2);
    term.test_write(b"\x1b[?2026l");
    mount(&term, OTHER, relative(INSTANCE, -1, -1));
    assert_eq!(term.webview_state(OTHER), WebviewState::Visible);
    term.test_write(b"\x1b[?2026h");
    assert_eq!(term.webview_placements().last().unwrap().id, OTHER);
    assert!(term.remove_webview(OTHER));
    assert!(!term.webview_placements().iter().any(|v| v.id == OTHER));
    assert_eq!(term.webview_state(OTHER), WebviewState::Unregistered);
    assert!(term.register_webview(OTHER));
    assert_eq!(term.webview_state(OTHER), WebviewState::Unplaced);
    assert!(!term.webview_placements().iter().any(|v| v.id == OTHER));
}

#[test]
fn parent_removal_orders_child_eviction_once_and_keeps_the_child_registered() {
    for method in [
        "individual",
        "registration",
        "all",
        "history",
        "alternate",
        "resize",
        "row",
        "replace",
    ] {
        let term = pane();
        if matches!(method, "alternate" | "resize") {
            term.test_write(b"\x1b[?1049h");
        }
        let anchor = match method {
            "resize" | "row" => AnchorKind::Active { col: 0, row: 4 },
            "history" => AT,
            _ => FIXED,
        };
        pair(&term, anchor);
        let mut expected = vec![evicted(OTHER)];
        match method {
            "individual" => {
                assert!(term.unmount_webview(INSTANCE));
                assert!(!term.unmount_webview(INSTANCE));
                expected.push(WebviewChange::Unmounted {
                    instance: Some(INSTANCE.to_owned()),
                });
            }
            "registration" => {
                assert!(term.remove_webview(INSTANCE));
            }
            "all" => {
                term.test_write(b"\x1b_Ounmount\x1b\\");
                expected.push(WebviewChange::Unmounted { instance: None });
            }
            "history" => {
                term.test_write(b"\x1b[6;1H\r\n");
                term.clear_scrollback();
                expected.push(evicted(INSTANCE));
            }
            "alternate" => {
                term.test_write(b"\x1b[?1049l");
                expected.push(evicted(INSTANCE));
            }
            "resize" => {
                resize(&term, 8, 4);
                expected.push(evicted(INSTANCE));
            }
            "row" => {
                term.test_write(b"\x1b[4;1H\x1b[L");
                assert_eq!(term.webview_placements()[0].row, 5);
                assert_eq!(term.webview_state(OTHER), WebviewState::Hidden);
                term.test_write(b"\x1b[M");
                assert_eq!(term.webview_placements()[1].row, 5);
                term.test_write(b"\x1b[5;1H\x1b[M");
                expected.push(evicted(INSTANCE));
            }
            "replace" => {
                term.test_write(b"\x1b[?1049h");
                assert_eq!(
                    term.mount_webview_with(
                        THIRD,
                        relative(INSTANCE, 0, 0),
                        1,
                        1,
                        Default::default()
                    ),
                    Err(WebviewError::ParentScreen)
                );
                assert!(term.mount_webview(INSTANCE, 8, 0, 1, 1).is_err());
                assert_eq!(term.webview_state(OTHER), WebviewState::Hidden);
                assert!(term.take_webview_changes().is_empty());
                mount(&term, INSTANCE, FIXED);
                expected.push(mounted(INSTANCE, 1, 1));
                assert_eq!(term.webview_state(INSTANCE), WebviewState::Visible);
            }
            _ => unreachable!(),
        }
        assert_eq!(term.take_webview_changes(), expected, "{method}");
        assert_eq!(
            term.webview_state(OTHER),
            WebviewState::Unplaced,
            "{method}"
        );
        mount(&term, OTHER, AT);
        assert_eq!(term.webview_state(OTHER), WebviewState::Visible);
    }
}

#[test]
fn fixed_anchors_survive_resize_without_touching_the_other_family_or_screen() {
    let term = pane();
    pair(&term, FIXED);
    term.test_write(b"\x1b[?1049h");
    mount(&term, THIRD, FIXED);
    mount(&term, FOURTH, relative(THIRD, 1, 1));
    let before = term.webview_placements();
    resize(&term, 3, 2);
    assert!(term.webview_placements().is_empty());
    assert_eq!(term.webview_state(THIRD), WebviewState::Hidden);
    resize(&term, 8, 6);
    term.test_write(b"\x1b[2S\x1b[3;1H\x1b[M\x1b[L");
    assert_eq!(term.webview_placements(), before);
    term.take_webview_changes();
    term.test_write(b"\x1b[?1049l");
    assert_eq!(
        term.take_webview_changes(),
        [evicted(FOURTH), evicted(THIRD)]
    );
    assert_eq!(term.webview_placements()[1].id, OTHER);
    assert_eq!(term.webview_state(INSTANCE), WebviewState::Visible);
}
