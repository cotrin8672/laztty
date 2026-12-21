use super::*;
use crate::{Screen, Size};

fn pane() -> TerminalSession {
    let term = TerminalSession::test_session(
        || {
            let mut screen = Screen::new(Size::new(8, 6).unwrap()).unwrap();
            assert!(screen.ghostty.enable_apc_v2());
            screen
        },
        |_| {},
        crossbeam_channel::never(),
        std::sync::mpsc::channel().0,
    );
    term.set_cell_size(10, 10);
    term
}

fn send(term: &TerminalSession, data: String) -> Vec<Vec<u8>> {
    term.worker.update(false, move |screen| {
        screen.write_output(data.as_bytes());
        (screen.take_replies(), true)
    })
}

fn request(term: &TerminalSession, cursor: &str, body: &str, response: &str) {
    let reply = send(term, format!("{cursor}\x1b_O{body}\x1b\\"));
    if response.is_empty() {
        assert!(reply.is_empty(), "{body}: {reply:?}");
    } else {
        assert_eq!(
            reply,
            [format!("\x1b_O{response}\x1b\\").into_bytes()],
            "{body}"
        );
    }
}

fn place(term: &TerminalSession, id: u32, cursor: &str, fields: &str) {
    request(
        term,
        cursor,
        &format!("a=T,i={id},p=1,C=1,{fields};YQ=="),
        &format!("i={id},p=1;OK"),
    );
}

fn reposition(term: &TerminalSession, id: u32, cursor: &str, fields: &str) {
    request(
        term,
        cursor,
        &format!("a=p,i={id},p=1,C=1,{fields}"),
        &format!("i={id},p=1;OK"),
    );
}

fn pair(term: &TerminalSession, cursor: &str, fixed: bool) -> (String, String) {
    place(
        term,
        1,
        cursor,
        if fixed { "c=1,r=1,orz_vp=1" } else { "c=1,r=1" },
    );
    place(term, 2, "", "c=1,r=1,P=1,Q=1,H=1,V=1");
    let views = term.webview_placements();
    (views[0].id.clone(), views[1].id.clone())
}

fn resize(term: &TerminalSession, cols: u16, rows: u16) {
    term.worker.update(false, move |s| {
        s.ghostty.resize(Size::new(cols, rows).unwrap()).unwrap();
        ((), true)
    });
}

fn intersects(term: &TerminalSession, id: &str) -> bool {
    let frame = term.frame_with_history(true).0;
    frame.webviews.iter().any(|view| {
        view.id == id && view.intersects((frame.cols, frame.rows), (10, 10), frame.scroll_fraction)
    })
}

#[test]
fn default_layout_and_signed_origins_survive_json() {
    let id = "0123456789abcdef0123456789abcdef";
    let original = serde_json::json!({"id": id, "col":2,"row":1,"rows":3,"cols":4});
    let legacy: WebviewPlacement = serde_json::from_value(original).unwrap();
    assert_eq!(legacy, placement(id, 2, 1, 4, 3));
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
    let term = pane();
    let (root, child) = pair(&term, "\x1b[3;4H", true);
    place(&term, 3, "\x1b[1;1H", "c=1,r=1,orz_vp=1");
    let original = term.webview_placements();
    for (id, fields, response) in [
        (1, "c=1,r=1,P=1,Q=1", "i=1,p=1;EINVAL"),
        (1, "c=1,r=1,P=3,Q=1", "i=1,p=1;EINVAL"),
        (3, "c=1,r=1,P=2,Q=1", "i=3,p=1;EINVAL"),
        (3, "c=1,r=1,P=4,Q=1", "i=3,p=1;ENOENT"),
        (1, "c=401,r=1", "i=1;EINVAL"),
        (1, "c=1,r=201", "i=1;EINVAL"),
        (1, "c=1,r=1,orz_vp=1,P=3,Q=1", "i=1;EINVAL"),
        (4, "c=1,r=1", "i=4,p=1;ENOENT"),
    ] {
        request(
            &term,
            "\x1b[1;1H",
            &format!("a=p,i={id},p=1,C=1,{fields}"),
            response,
        );
        assert_eq!(term.webview_placements(), original, "{fields}");
    }

    // The newer root appears later in mount order. After the resize it
    // is fully clipped but its relative child still inherits its origin.
    reposition(&term, 2, "", "c=1,r=1,P=1,Q=1,H=-2,V=-3");
    reposition(&term, 1, "\x1b[6;8H", "c=1,r=1,orz_vp=1,X=3,Y=4");
    resize(&term, 7, 5);
    let views = term.webview_placements();
    assert_eq!(views.len(), 2, "{views:?}");
    let relative = &views[1];
    assert_eq!(
        (
            relative.id.as_str(),
            relative.col,
            relative.row,
            relative.parent_offset_x,
            relative.parent_offset_y
        ),
        (child.as_str(), 5, 2, 3, 4),
    );
    assert!(relative.viewport_fixed);
    assert!(!intersects(&term, &root));
    assert!(intersects(&term, &child));
}

#[test]
fn placement_layout_updates_keep_named_geometry_held_until_release() {
    let term = pane();
    place(&term, 1, "\x1b[1;1H", "c=2,r=1,X=13,Y=14,z=-1");
    place(&term, 2, "", "c=1,r=1,P=1,Q=1,H=2,V=0,z=-2");
    let start = term.webview_placements();
    let child = &start[0].id;
    let root = &start[1].id;
    assert_eq!(
        (start[0].parent_offset_x, start[0].parent_offset_y),
        (13, 14)
    );
    term.test_write(b"\x1b[?2026h");
    reposition(&term, 1, "\x1b[1;1H", "c=2,r=1,X=13,Y=14,z=-3");
    assert_eq!(term.webview_placements(), start);
    term.test_write(b"\x1b[?2026l");

    let views = term.webview_placements();
    assert_eq!(views[0].id, *root);
    assert_eq!(views[1].id, *child);
    assert_eq!(
        (
            views[0].col,
            views[0].row,
            views[0].cols,
            views[0].offset_x,
            views[0].offset_y
        ),
        (0, 0, 2, 13, 14)
    );
    reposition(&term, 1, "\x1b[1;1H", "c=2,r=1,X=13,Y=14,z=-3");
    assert_eq!(term.webview_placements(), views);
    reposition(&term, 1, "\x1b[1;1H", "c=2,r=1,X=4,Y=2,z=-3");
    let updated = term.webview_placements();
    assert_eq!(
        (updated[1].parent_offset_x, updated[1].parent_offset_y),
        (4, 2)
    );
    assert_eq!(updated[0].interactive, Some(true));

    reposition(&term, 1, "\x1b[3;4H", "c=1,r=1,orz_vp=1,X=13,Y=14,z=-3");
    reposition(&term, 1, "\x1b[3;2H", "c=1,r=1");
    let views = term.webview_placements();
    assert_eq!(
        views
            .iter()
            .map(|view| view.id.as_str())
            .collect::<Vec<_>>(),
        [child.as_str(), root.as_str()]
    );
    assert_eq!((views[0].col, views[0].row), (3, 2));
    assert_eq!((views[1].col, views[1].row), (1, 2));
    assert_eq!(
        (views[1].zindex, views[1].offset_x, views[1].offset_y),
        (-1, 0, 0)
    );
    assert_eq!((views[0].parent_offset_x, views[0].parent_offset_y), (0, 0));
    assert!(views.iter().all(|view| !view.viewport_fixed));
}

#[test]
fn fixed_and_scrolling_families_resolve_against_each_attachment_and_reflow() {
    let term = pane();
    term.test_write(b"0123456789abcdef");
    let (root, child) = pair(&term, "\x1b[2;4H", false);
    place(&term, 3, "\x1b[3;4H", "c=1,r=1,orz_vp=1");
    place(&term, 4, "", "c=1,r=1,P=3,Q=1,H=1,V=1");
    term.test_write(b"\x1b[?1049h");
    assert!(term.webview_placements().is_empty());
    resize(&term, 6, 6);
    term.test_write(b"\x1b[?1049l");
    let views = term.webview_placements();
    assert_eq!((views[0].col, views[0].row), (5, 1));
    assert!(!intersects(&term, &child));
    assert!(term.apc_document(&child).is_some());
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
    reposition(&term, 3, "\x1b[3;4H", "c=1,r=1,orz_vp=1,X=3,Y=4");
    assert_eq!(
        term.frame_for_attachment(1, true).0.webviews,
        history.webviews
    );
    term.test_write(b"\x1b[?2026l");
    let updated = term.frame_for_attachment(1, true).0.webviews;
    let fixed = updated
        .iter()
        .find(|view| view.id == expected[2].id)
        .unwrap();
    let fixed_child = updated
        .iter()
        .find(|view| view.id == expected[3].id)
        .unwrap();
    assert_eq!((fixed.offset_x, fixed.offset_y), (3, 4));
    assert_eq!(
        (fixed_child.parent_offset_x, fixed_child.parent_offset_y),
        (3, 4)
    );
    term.clear_scrollback();
    assert!(term.apc_document(&root).is_none());
    assert!(term.apc_document(&child).is_none());
    assert_eq!(term.webview_placements().len(), 2);
}

#[test]
fn candidate_margins_are_per_axis_and_only_pinned_roots_scroll() {
    let term = pane();
    term.test_write(b"\x1b[6;1H\r\n");
    place(&term, 1, "\x1b[1;1H", "c=1,r=1,X=6,Y=9");
    place(&term, 2, "", "c=1,r=1,P=1,Q=1,H=-1,V=-3,Y=9");
    place(&term, 3, "\x1b[1;1H", "c=1,r=1,orz_vp=1,X=6,Y=9");
    place(&term, 4, "", "c=1,r=1,P=3,Q=1,H=-1,V=-3,X=6,Y=9");
    term.scroll_precise(0.2);
    let views = term.webview_placements_with_overscan(true);
    assert_eq!(views.len(), 3);
    let child = &views[1];
    assert_eq!((child.col, child.row), (-1, -3));
    let id = &child.id;
    assert!(!intersects(&term, id));
    term.scroll_precise(0.1);
    assert!(intersects(&term, id));
    assert_eq!(term.webview_placements().len(), 2);
    term.test_write(b"\x1b[?2026h");
    assert_eq!(term.webview_placements_with_overscan(true), views);
    assert_eq!(term.webview_placements().len(), 2);
    term.test_write(b"\x1b[?2026l");
    reposition(&term, 2, "", "c=1,r=1,P=1,Q=1,H=-1,V=-1");
    assert!(intersects(&term, id));
    term.test_write(b"\x1b[?2026h");
    assert_eq!(term.webview_placements().last().unwrap().id, *id);
    request(&term, "", "a=d,d=I,i=2", "i=2;OK");
    assert!(!intersects(&term, id));
    assert!(term.apc_document(id).is_none());
    request(&term, "", "a=t,i=2;YQ==", "i=2;OK");
    assert!(term.apc_document(id).is_none());
    assert!(!intersects(&term, id));
    term.test_write(b"\x1b[?2026l");
}

#[test]
fn parent_removal_retires_old_routes_and_keeps_child_content() {
    for method in [
        "individual",
        "release",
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
        let (cursor, fixed) = match method {
            "resize" | "row" => ("\x1b[5;1H", false),
            "history" => ("\x1b[1;1H", false),
            _ => ("\x1b[3;4H", true),
        };
        let (root, child) = pair(&term, cursor, fixed);
        match method {
            "individual" => {
                request(&term, "", "a=d,d=i,i=1,p=1", "i=1,p=1;OK");
                request(&term, "", "a=d,d=i,i=1,p=1", "i=1,p=1;ENOENT");
            }
            "release" => {
                request(&term, "", "a=d,d=I,i=1", "i=1;OK");
                request(&term, "", "a=p,i=1,p=1,c=1,r=1", "i=1,p=1;ENOENT");
            }
            "all" => request(&term, "", "a=d,d=a", ""),
            "history" => {
                term.test_write(b"\x1b[6;1H\r\n");
                term.clear_scrollback();
            }
            "alternate" => term.test_write(b"\x1b[?1049l"),
            "resize" => resize(&term, 8, 4),
            "row" => {
                term.test_write(b"\x1b[4;1H\x1b[L");
                assert_eq!(term.webview_placements()[0].row, 5);
                assert!(!intersects(&term, &child));
                term.test_write(b"\x1b[M");
                assert_eq!(term.webview_placements()[1].row, 5);
                term.test_write(b"\x1b[5;1H\x1b[M");
            }
            "replace" => {
                term.test_write(b"\x1b[?1049h");
                request(
                    &term,
                    "",
                    "a=T,i=3,p=1,c=1,r=1,P=1,Q=1;YQ==",
                    "i=3,p=1;EINVAL",
                );
                request(&term, "", "a=p,i=1,p=1,c=1,r=1,orz_vp=1", "i=1,p=1;EINVAL");
                assert!(term.webview_placements().is_empty());
                assert!(term.apc_document(&child).is_some());
                place(&term, 1, "\x1b[3;4H", "c=1,r=1,orz_vp=1");
                assert_eq!(term.webview_placements().len(), 1);
                assert_ne!(term.webview_placements()[0].id, root);
            }
            _ => unreachable!(),
        }
        assert!(term.apc_document(&root).is_none(), "{method}");
        assert!(term.apc_document(&child).is_none(), "{method}");
        reposition(&term, 2, "\x1b[1;1H", "c=1,r=1");
        let fresh = term.webview_placements().last().unwrap().id.clone();
        assert_ne!(fresh, child, "{method}");
        assert!(intersects(&term, &fresh), "{method}");
    }
}

#[test]
fn moving_a_parent_is_not_blocked_by_a_different_anchor_on_the_other_screen() {
    let term = pane();
    place(&term, 1, "\x1b[1;1H", "c=1,r=1");
    let primary = term.webview_placements()[0].id.clone();
    term.test_write(b"\x1b[?1049h");
    place(&term, 2, "\x1b[2;2H", "c=1,r=1");
    place(&term, 3, "", "c=1,r=1,P=2,Q=1,H=1,V=1");
    let before = term.webview_placements();
    assert_eq!(before.len(), 2);
    reposition(&term, 2, "\x1b[3;3H", "c=1,r=1");
    let after = term.webview_placements();
    assert_eq!(after.len(), 2);
    for old in &before {
        let new = after.iter().find(|view| view.id == old.id).unwrap();
        assert_eq!((new.col, new.row), (old.col + 1, old.row + 1));
    }
    term.test_write(b"\x1b[?1049l");
    assert_eq!(term.webview_placements().len(), 1);
    assert_eq!(term.webview_placements()[0].id, primary);
    assert!(
        before
            .iter()
            .all(|view| term.apc_document(&view.id).is_none())
    );
}

#[test]
fn fixed_anchors_survive_resize_without_touching_the_other_family_or_screen() {
    let term = pane();
    let (root, child) = pair(&term, "\x1b[3;4H", true);
    term.test_write(b"\x1b[?1049h");
    place(&term, 3, "\x1b[3;4H", "c=1,r=1,orz_vp=1");
    place(&term, 4, "", "c=1,r=1,P=3,Q=1,H=1,V=1");
    let before = term.webview_placements();
    resize(&term, 3, 2);
    assert!(term.webview_placements().is_empty());
    assert!(term.apc_document(&before[0].id).is_some());
    resize(&term, 8, 6);
    term.test_write(b"\x1b[2S\x1b[3;1H\x1b[M\x1b[L");
    assert_eq!(term.webview_placements(), before);
    term.test_write(b"\x1b[?1049l");
    for view in &before {
        assert!(term.apc_document(&view.id).is_none());
    }
    assert_eq!(term.webview_placements()[1].id, child);
    assert!(intersects(&term, &root));
}
