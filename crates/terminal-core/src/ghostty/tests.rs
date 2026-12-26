use super::*;
use crate::Screen;

use crate::webview_placement::Extent;

const MOUNT: &[u8] = b"\x1b_Oa=T,i=1,p=1,r=3,c=4,C=1;YQ==\x1b\\";
const UNPLACE: &[u8] = b"\x1b_Oa=d,d=i,i=1,p=1\x1b\\";
const PLACE: &[u8] = b"\x1b_Oa=p,i=1,p=1,r=3,c=4,C=1\x1b\\";
const DELETE_VISIBLE: &[u8] = b"\x1b_Oa=d,d=a\x1b\\";

impl Terminal {
    fn visible_origin(&self) -> Option<(i32, i32)> {
        self.placements()
            .first()
            .map(|anchor| (anchor.col, anchor.row))
    }

    fn replies(&mut self) -> Vec<Vec<u8>> {
        self.take_events()
            .into_iter()
            .filter_map(|event| match event {
                NativeEvent::PtyWrite(reply) => Some(reply),
                _ => None,
            })
            .collect()
    }

    fn assert_apc(&mut self, input: &[u8], response: &[u8]) {
        self.write(input);
        assert_eq!(self.replies(), [response], "input={input:?}");
    }

    fn place_at(&mut self, id: usize, col: u16, row: u16, extent: Extent) -> String {
        let Extent { cols, rows } = extent;
        self.assert_apc(
            format!(
                "\x1b7\x1b[{};{}H\x1b_Oa=T,i={id},p=1,r={rows},c={cols},C=1;YQ==\x1b\\\x1b8",
                row + 1,
                col + 1
            )
            .as_bytes(),
            format!("\x1b_Oi={id},p=1;OK\x1b\\").as_bytes(),
        );
        self.anchors.last().unwrap().id.as_str().to_owned()
    }

    fn remount(&mut self, id: usize, col: u16, row: u16, extent: Extent) {
        let Extent { cols, rows } = extent;
        self.assert_apc(
            format!(
                "\x1b7\x1b[{};{}H\x1b_Oa=p,i={id},p=1,r={rows},c={cols},C=1\x1b\\\x1b8",
                row + 1,
                col + 1
            )
            .as_bytes(),
            format!("\x1b_Oi={id},p=1;OK\x1b\\").as_bytes(),
        );
    }
}

fn terminal(cols: u16, rows: u16) -> Terminal {
    let mut terminal = Terminal::new(Size::new(cols, rows).unwrap()).unwrap();
    assert!(terminal.enable_apc_v2());
    terminal
}

#[test]
fn only_bounded_printable_apcs_reach_the_v2_dispatcher() {
    use crate::orzma_v2::wire::MAX_APC;

    // A full 256-byte header with a zero-padded ID, then a 4096-byte
    // base64 body ("XXX" per quartet). It is a valid query, not just padding.
    let mut exact = b"Oa=q,i=".to_vec();
    exact.resize(256, b'0');
    exact.extend_from_slice(b"7;");
    exact.extend_from_slice(&b"WFhY".repeat(1024));
    assert_eq!(exact.len(), MAX_APC);
    let mut over = exact.clone();
    over.push(b'A');

    for (case, payload, dispatched) in [
        ("exact limit", exact.as_slice(), true),
        ("one over", over.as_slice(), false),
        ("control byte", b"Oa=q,i=7;WF\x07hY".as_slice(), false),
    ] {
        let mut screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
        assert!(screen.ghostty.enable_apc_v2());
        // Let the native capture return even the oversized body. Otherwise
        // its own cap could mask a broken Rust observer.
        assert!(screen.ghostty.native.set_apc_limit(MAX_APC + 1));
        screen.write_output(b"\x1b_");
        screen.write_output(payload);
        screen.write_output(b"\x1b");
        // An oversized frame can also be discarded later by wire::parse, so
        // observe the exact handoff as well as the dispatcher's PTY reply.
        assert_eq!(
            screen.ghostty.awaiting_v2.as_deref(),
            dispatched.then_some(payload),
            "{case}"
        );
        screen.write_output(b"\\");
        let replies = screen.take_replies();
        if dispatched {
            assert_eq!(replies, [b"\x1b_Oi=7;OK\x1b\\".to_vec()], "{case}");
        } else {
            assert!(replies.is_empty(), "{case}: {replies:?}");
        }
    }
}

#[test]
fn applies_apc_at_the_cursor_before_processing_trailing_output() {
    let input = [b"\x1b[3;5H", MOUNT, b"\x1b[1;1H"].concat();
    for chunk in 1..=input.len() {
        let mut terminal = terminal(10, 5);
        for data in input.chunks(chunk) {
            terminal.write(data);
        }
        let anchor = terminal.placements().into_iter().next().unwrap();
        assert_eq!(
            (anchor.col, anchor.row, anchor.cols, anchor.rows),
            (4, 2, 4, 3)
        );
    }
}

#[test]
fn aborted_and_malformed_apc_do_not_place() {
    let mut terminal = terminal(10, 5);
    terminal.write(&MOUNT[..MOUNT.len() - 1]);
    assert!(terminal.placements().is_empty());
    assert!(terminal.replies().is_empty());
    terminal.write(b"[1;1H");
    assert!(terminal.placements().is_empty());
    assert!(terminal.replies().is_empty());

    let payload = &MOUNT[..MOUNT.len() - 2];
    for invalid in [
        b"\x18".as_slice(),
        b"\x1a",
        b"\x9c",
        b"\x7f\x1b\\",
        b"\x07\x1b\\",
    ] {
        terminal.write(&[payload, invalid].concat());
        assert!(terminal.placements().is_empty(), "{invalid:?}");
        assert!(terminal.replies().is_empty(), "{invalid:?}");
    }
    terminal.write(b"\x1b^Oa=T,i=1,p=1,r=3,c=4,C=1;YQ==\x1b\\");
    assert!(terminal.placements().is_empty());
    assert!(terminal.replies().is_empty());
}

#[test]
fn processes_place_and_delete_in_stream_order() {
    let mut terminal = terminal(10, 5);
    terminal.write(&[MOUNT, UNPLACE].concat());
    assert!(terminal.placements().is_empty());
    assert_eq!(terminal.replies(), [b"\x1b_Oi=1,p=1;OK\x1b\\"; 2]);
    terminal.write(&[UNPLACE, b"\x1b[2;3H", PLACE].concat());
    assert_eq!(terminal.visible_origin(), Some((2, 1)));
    assert_eq!(
        terminal.replies(),
        [
            b"\x1b_Oi=1,p=1;ENOENT\x1b\\".as_slice(),
            b"\x1b_Oi=1,p=1;OK\x1b\\",
        ]
    );
    terminal.assert_apc(
        b"\x1b_Oa=d,d=i,i=2,p=1\x1b\\",
        b"\x1b_Oi=2,p=1;ENOENT\x1b\\",
    );
    assert_eq!(terminal.visible_origin(), Some((2, 1)));
    terminal.write(DELETE_VISIBLE);
    assert!(terminal.placements().is_empty());
}

#[test]
fn placement_requires_content_in_the_current_pane_and_a_complete_frame() {
    let mut terminal = terminal(10, 5);
    let mut other_pane = self::terminal(10, 5);
    terminal.assert_apc(MOUNT, b"\x1b_Oi=1,p=1;OK\x1b\\");
    other_pane.assert_apc(PLACE, b"\x1b_Oi=1,p=1;ENOENT\x1b\\");
    assert!(other_pane.placements().is_empty());

    other_pane.write(&MOUNT[..MOUNT.len() - 1]);
    other_pane.disable_apc_v2();
    assert!(other_pane.enable_apc_v2());
    other_pane.write(b"\\");
    assert!(other_pane.placements().is_empty());
    assert!(other_pane.replies().is_empty());
    assert_eq!(terminal.placements().len(), 1);
}

#[test]
fn placement_clips_across_the_same_ghostty_viewport_as_the_cells() {
    let mut terminal = terminal(10, 5);
    terminal.write(b"\x1b[2;3HM\x1b[2;3H");
    terminal.write(MOUNT);
    let id = terminal.placements()[0].id.clone();
    terminal.write(b"\x1b[5;1H\r\n1\r\n2\r\n3");
    assert_eq!(terminal.visible_origin(), Some((2, -2)));
    terminal.write(b"\r\n4");
    assert!(terminal.placements().is_empty());
    assert!(terminal.apc_document(&id).is_some());
    terminal.scroll(Scroll::Delta(4));
    let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
    let frame = terminal.frame(&screen).unwrap();
    let [anchor] = frame.webviews.as_slice() else {
        panic!("expected one placement")
    };
    assert_eq!((frame.scroll_offset, anchor.col, anchor.row), (4, 2, 1));
    assert_eq!(frame.cells[12].text, "M");
    terminal.clear_scrollback();
    assert!(terminal.apc_document(&id).is_none());
}

#[test]
fn inactive_primary_pin_reflows_and_resumes_after_alternate_screen() {
    let mut terminal = terminal(8, 6);
    terminal.write(b"0123456789abcdef\x1b[2;4H");
    terminal.write(MOUNT);
    let id = terminal.placements()[0].id.clone();
    assert_eq!(terminal.visible_origin(), Some((3, 1)));
    terminal.write(b"\x1b[?1049h\x1b[Halt");
    assert!(terminal.placements().is_empty());
    assert!(terminal.apc_document(&id).is_some());
    terminal.resize(Size::new(6, 6).unwrap()).unwrap();
    terminal.write(b"\x1b[?1049l");
    let frame = terminal
        .frame(&Screen::new(Size::new(6, 6).unwrap()).unwrap())
        .unwrap();
    let [anchor] = frame.webviews.as_slice() else {
        panic!("expected one placement")
    };
    assert_eq!(
        (anchor.id.as_str(), anchor.col, anchor.row),
        (id.as_str(), 5, 1)
    );
    assert_eq!(frame.cells[11].text, "b");
}

#[test]
fn alternate_pin_moves_with_output_and_is_discarded_on_exit() {
    let mut terminal = terminal(10, 8);
    terminal.write(b"\x1b[?1049h\x1b[5;4HM");
    let extent = Extent::new(4, 3).unwrap();
    let id = terminal.place_at(1, 3, 4, extent);
    terminal.assert_apc(
        b"\x1b_Oa=p,i=1,p=1,c=401,r=3,C=1\x1b\\",
        b"\x1b_Oi=1;EINVAL\x1b\\",
    );
    assert_eq!(terminal.visible_origin(), Some((3, 4)));
    terminal.write(b"\x1b[2S");
    assert_eq!(terminal.visible_origin(), Some((3, 2)));
    terminal.write(b"\x1b[8S");
    assert!(terminal.apc_document(&id).is_none());
    let fresh = terminal.place_at(1, 1, 1, extent);
    terminal.write_screen_change(b"\x1b[?1049l");
    terminal.write(b"\x1b[?1049h");
    assert!(terminal.apc_document(&fresh).is_none());
    assert!(terminal.placements().is_empty());
}

#[test]
fn alternate_blank_anchor_survives_exact_clamp_until_the_next_scroll() {
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    assert!(screen.ghostty.enable_apc_v2());
    screen.write_output(b"\x1b[?1049h");
    let extent = Extent::new(4, 3).unwrap();
    let id = screen.ghostty.place_at(1, 0, 2, extent);
    screen.write_output(b"\x1b[2S");
    assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
    screen.write_output(b"\x1b[Hpaint\x1b[2K");
    assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
    screen.write_output(b"\x1b[3;1H\n");
    assert!(screen.ghostty.apc_document(&id).is_none());

    let id = screen.ghostty.place_at(1, 0, 2, extent);
    screen.write_output(b"\x1b[3S");
    assert!(screen.ghostty.apc_document(&id).is_none());
}

#[test]
fn alternate_tail_retires_a_pin_in_one_burst_of_native_output() {
    for chunks in [1, 6] {
        let mut terminal = terminal(10, 3);
        terminal.write(b"\x1b[?1049h\x1b[3;1H");
        let id = terminal.place_at(1, 0, 2, Extent::new(4, 3).unwrap());
        // A last-row pin initially has no successor. Its successor must
        // be observed before the three scrolls clamp the old pin to row 0.
        for bytes in b"\r\n\r\n\r\n".chunks(chunks) {
            terminal.write(bytes);
        }
        assert!(terminal.placements().is_empty(), "{chunks}-byte reads");
        assert!(terminal.apc_document(&id).is_none(), "{chunks}-byte reads");
    }
}

#[test]
fn alternate_anchor_above_subregion_stays_mounted_if_only_region_scrolls() {
    let mut terminal = terminal(10, 5);
    terminal.write(b"\x1b[?1049h\x1b[2;5r\x1b[5;1H");
    terminal.place_at(1, 0, 0, Extent::new(4, 3).unwrap());
    terminal.write(b"one\r\ntwo\r\nthree\r\nfour\r\n");
    assert_eq!(terminal.visible_origin(), Some((0, 0)));
}

#[test]
fn cursor_placement_obeys_decom_and_named_remount_reuses_content() {
    let mut terminal = terminal(10, 5);
    terminal.write(b"\x1b[1;3H");
    terminal.assert_apc(MOUNT, b"\x1b_Oi=1,p=1;OK\x1b\\");
    assert_eq!(terminal.visible_origin(), Some((2, 0)));
    let first = terminal.placements()[0].id.clone();
    terminal.write(b"\x1b[2;4r\x1b[?6h");
    terminal.assert_apc(UNPLACE, b"\x1b_Oi=1,p=1;OK\x1b\\");
    assert!(terminal.apc_document(&first).is_none());
    terminal.assert_apc(PLACE, b"\x1b_Oi=1,p=1;OK\x1b\\");
    assert_eq!(terminal.visible_origin(), Some((0, 1)));
    assert_ne!(terminal.placements()[0].id, first);
    assert_eq!(
        terminal
            .apc_document(&terminal.placements()[0].id)
            .unwrap()
            .text(),
        "a"
    );
}

#[test]
fn placement_limit_counts_hidden_primary_instances_and_allows_remounting_at_capacity() {
    let mut terminal = terminal(10, 5);
    let extent = Extent::new(3, 2).unwrap();
    let ids: Vec<_> = (1..=7)
        .map(|i| terminal.place_at(i, 1, 1, extent))
        .collect();
    terminal.write(b"\x1b[?1049h");
    let alternate: Vec<_> = (8..=MAX_PLACEMENTS)
        .map(|i| terminal.place_at(i, 2, 2, extent))
        .collect();
    assert!(terminal.apc_document(&ids[0]).is_some());
    assert_eq!(terminal.placements().len(), 5);
    terminal.assert_apc(
        b"\x1b_Oa=T,i=13,p=1,c=3,r=2,C=1;YQ==\x1b\\",
        b"\x1b_Oi=13,p=1;ENOSPC\x1b\\",
    );
    assert_eq!(terminal.placements().len(), 5);

    terminal.remount(8, 3, 3, extent);
    let top = terminal.placements().pop().unwrap();
    assert_eq!(
        (top.id.as_str(), top.col, top.row),
        (alternate[0].as_str(), 3, 3)
    );
    terminal.assert_apc(b"\x1b_Oa=d,d=i,i=7,p=1\x1b\\", b"\x1b_Oi=7,p=1;OK\x1b\\");
    let new = terminal.place_at(13, 0, 0, extent);

    terminal.write(b"\x1b[?1049l");
    assert!(terminal.apc_document(&alternate[0]).is_none());
    assert!(terminal.apc_document(&new).is_none());
    assert!(terminal.apc_document(&ids[6]).is_none());
    assert_eq!(
        terminal
            .placements()
            .iter()
            .map(|view| view.id.as_str())
            .collect::<Vec<_>>(),
        ids[..6]
    );
}

#[test]
fn overlapping_placements_keep_mount_order_in_frames_and_failed_remounts_are_atomic() {
    let mut terminal = terminal(10, 5);
    let extent = Extent::new(3, 2).unwrap();
    let first = terminal.place_at(1, 0, 0, extent);
    let second = terminal.place_at(2, 0, 0, extent);
    let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
    let frame = terminal.frame(&screen).unwrap();
    assert_eq!(frame.webviews, terminal.placements());
    assert_eq!(frame.webviews.last().unwrap().id, second);

    terminal.remount(1, 0, 0, extent);
    let placements = terminal.placements();
    assert_eq!(placements.last().unwrap().id, first);
    terminal.assert_apc(
        b"\x1b_Oa=p,i=2,p=1,c=401,r=2,C=1\x1b\\",
        b"\x1b_Oi=2;EINVAL\x1b\\",
    );
    assert_eq!(terminal.placements(), placements);
    terminal.assert_apc(b"\x1b_Oa=d,d=I,i=2,p=1\x1b\\", b"\x1b_Oi=2,p=1;OK\x1b\\");
    assert_eq!(terminal.placements(), [placements[1].clone()]);
}

#[test]
fn terminating_one_pane_does_not_cancel_a_different_pending_apc() {
    let mut terminal = terminal(10, 5);
    let mut other = self::terminal(10, 5);
    for pane in [&mut terminal, &mut other] {
        pane.write(&MOUNT[..MOUNT.len() - 1]);
        assert!(pane.replies().is_empty());
    }
    terminal.disable_apc_v2();
    other.assert_apc(b"\\", b"\x1b_Oi=1,p=1;OK\x1b\\");
    assert_eq!(other.placements().len(), 1);

    assert!(terminal.enable_apc_v2());
    terminal.write(b"\\");
    assert!(terminal.placements().is_empty());
    assert!(terminal.replies().is_empty());
}

#[test]
fn alternate_discard_and_delete_visible_are_isolated_to_the_pane() {
    let mut terminal = terminal(10, 5);
    let extent = Extent::new(3, 2).unwrap();
    let primary = terminal.place_at(1, 3, 0, extent);

    terminal.write(b"\x1b[?1049h");
    let discarded = terminal.place_at(2, 1, 1, extent);
    let later = terminal.place_at(3, 2, 4, extent);
    terminal.write(b"\x1b[2S");
    assert!(terminal.apc_document(&discarded).is_none());
    assert_eq!(terminal.visible_origin(), Some((2, 2)));
    assert_eq!(terminal.placements()[0].id, later);
    assert!(terminal.apc_document(&primary).is_some());

    let mut other_pane = self::terminal(10, 5);
    let other = other_pane.place_at(1, 0, 0, extent);
    assert_ne!(other, primary);
    terminal.write(&[DELETE_VISIBLE, b"\x1b[?1049l"].concat());
    assert!(terminal.apc_document(&later).is_none());
    assert_eq!(terminal.placements()[0].id, primary);
    terminal.write(DELETE_VISIBLE);
    assert!(terminal.placements().is_empty());
    assert_eq!(other_pane.placements()[0].id, other);
}

#[test]
fn replies_and_projection_preserve_place_delete_remount_in_one_read() {
    let mut terminal = terminal(10, 5);
    terminal.write(&[MOUNT, UNPLACE, PLACE].concat());
    assert_eq!(terminal.replies(), [b"\x1b_Oi=1,p=1;OK\x1b\\"; 3]);
    let views = terminal.placements();
    assert_eq!(views.len(), 1);
    assert_eq!((views[0].cols, views[0].rows), (4, 3));
    assert_eq!(terminal.apc_document(&views[0].id).unwrap().text(), "a");
    assert!(terminal.replies().is_empty());
}

#[test]
fn screen_retirement_and_visible_delete_differ_in_reply_from_named_delete() {
    let mut terminal = terminal(10, 5);
    terminal.write(b"\x1b[?1049h");
    terminal.assert_apc(MOUNT, b"\x1b_Oi=1,p=1;OK\x1b\\");
    let alternate = terminal.placements()[0].id.clone();
    terminal.write(b"\x1b[?1049l");
    assert!(terminal.apc_document(&alternate).is_none());
    assert!(terminal.replies().is_empty());
    terminal.assert_apc(PLACE, b"\x1b_Oi=1,p=1;OK\x1b\\");
    let primary = terminal.placements()[0].id.clone();
    terminal.write(DELETE_VISIBLE);
    assert!(terminal.apc_document(&primary).is_none());
    assert!(terminal.replies().is_empty());
}

#[test]
fn repeated_named_placements_keep_a_new_identity_only_after_delete() {
    let mut terminal = terminal(10, 5);
    let extent = Extent::new(3, 2).unwrap();
    let old = terminal.place_at(1, 0, 0, extent);
    let second = terminal.place_at(2, 0, 0, extent);
    terminal.assert_apc(UNPLACE, b"\x1b_Oi=1,p=1;OK\x1b\\");
    terminal.remount(1, 0, 0, extent);
    let fresh = terminal.placements()[1].id.clone();
    for _ in 0..4096 {
        terminal.remount(1, 0, 0, extent);
    }
    let live = terminal.placements();
    assert_eq!(
        live.iter().map(|view| view.id.as_str()).collect::<Vec<_>>(),
        [second.as_str(), fresh.as_str()]
    );
    assert!(terminal.apc_document(&old).is_none());
    assert_ne!(old, fresh);
}

#[test]
fn repeatedly_moving_parent_then_deleting_it_does_not_leave_a_child() {
    let mut terminal = terminal(10, 5);
    let size = Extent::new(1, 1).unwrap();
    let root = terminal.place_at(1, 0, 0, size);
    terminal.assert_apc(
        b"\x1b_Oa=T,i=2,p=1,P=1,Q=1,H=1,V=1,c=1,r=1;YQ==\x1b\\",
        b"\x1b_Oi=2,p=1;OK\x1b\\",
    );
    let child = terminal.placements()[1].id.clone();
    for _ in 0..4096 {
        terminal.remount(1, 1, 0, size);
    }
    assert_eq!(terminal.placements().len(), 2);
    terminal.write(DELETE_VISIBLE);
    assert!(terminal.placements().is_empty());
    assert!(terminal.apc_document(&root).is_none());
    assert!(terminal.apc_document(&child).is_none());
    terminal.assert_apc(
        b"\x1b_Oa=p,i=2,p=1,c=1,r=1,C=1\x1b\\",
        b"\x1b_Oi=2,p=1;OK\x1b\\",
    );
}

#[test]
fn alternate_line_edits_move_only_anchors_inside_the_scroll_margins() {
    use crate::control_strings::ControlStrings;

    let native = terminal(10, 10);
    let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
    let terminal = &mut screen.ghostty;
    let extent = Extent::new(3, 2).unwrap();
    let outside = terminal.place_at(1, 0, 0, extent);
    let moved = terminal.place_at(2, 0, 4, extent);
    let evicted = terminal.place_at(3, 0, 7, extent);

    for byte in b"\x1b[5;1H\x1b[2L" {
        controls.advance(&mut screen, &[*byte]);
    }
    let frame = screen.frame();
    assert_eq!(
        frame
            .webviews
            .iter()
            .map(|view| view.row)
            .collect::<Vec<_>>(),
        [0, 6]
    );
    assert_eq!(frame.cells[60].text, "M");
    assert_eq!(frame.webviews[1].id, moved);
    assert!(screen.ghostty.apc_document(&evicted).is_none());

    controls.advance(&mut screen, b"\x1b[5;1H\x1b[2M");
    assert_eq!(screen.frame().webviews[1].row, 4);
    assert_eq!(screen.frame().cells[40].text, "M");
    controls.advance(&mut screen, b"\x1b[5;1H\x1b[M");
    assert_eq!(screen.frame().webviews.len(), 1);
    assert_eq!(screen.frame().webviews[0].id, outside.as_str());
}

#[test]
fn alternate_partial_scroll_up_down_respects_the_active_margins() {
    use crate::control_strings::ControlStrings;

    let mut native = terminal(10, 10);
    native.write(b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
    native.place_at(1, 0, 4, Extent::new(3, 2).unwrap());
    let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[2T");
    assert_eq!(screen.frame().webviews[0].row, 6);
    assert_eq!(screen.frame().cells[60].text, "M");
    controls.advance(&mut screen, b"\x1b[2S");
    assert_eq!(screen.frame().webviews[0].row, 4);
    assert_eq!(screen.frame().cells[40].text, "M");
}

#[test]
fn alternate_partial_reverse_index_and_linefeed_retire_the_dropped_row() {
    use crate::control_strings::ControlStrings;

    let mut native = terminal(10, 10);
    native.write(b"\x1b[?1049h\x1b[3;8r\x1b[3;1HM");
    let extent = Extent::new(3, 2).unwrap();
    let outside = native.place_at(2, 0, 1, extent);
    let id = native.place_at(1, 0, 2, extent);
    let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[3;1H\x1bM");
    assert_eq!(screen.frame().webviews[1].row, 3);
    assert_eq!(screen.frame().cells[30].text, "M");
    controls.advance(&mut screen, b"\x1b[8;1H\n");
    assert_eq!(screen.frame().webviews[1].row, 2);
    assert_eq!(screen.frame().cells[20].text, "M");
    controls.advance(&mut screen, b"\n");
    assert_eq!(screen.frame().webviews.len(), 1);
    assert_eq!(screen.frame().webviews[0].id, outside);
    assert!(screen.ghostty.apc_document(&id).is_none());
}

#[test]
fn primary_partial_insert_delete_carry_actual_native_text_under_the_view() {
    use crate::control_strings::ControlStrings;

    let native = terminal(14, 10);
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[3;8r\x1b[5;5HM");
    let id = screen.ghostty.place_at(1, 4, 4, Extent::new(2, 1).unwrap());

    for chunk in [b"\x1b[5;1H\x1b[".as_slice(), b"L"] {
        controls.advance(&mut screen, chunk);
    }
    let frame = screen.frame();
    assert_eq!(frame.webviews[0].row, 5);
    assert_eq!(frame.cells[5 * 14 + 4].text, "M");

    controls.advance(&mut screen, b"\x1b[M");
    assert_eq!(screen.frame().webviews[0].row, 4);
    controls.advance(&mut screen, b"\x1b[M");
    assert!(screen.frame().webviews.is_empty());
    assert!(screen.ghostty.apc_document(&id).is_none());
}

#[test]
fn alternate_linefeed_inside_left_right_margins_carries_only_affected_cells() {
    use crate::control_strings::ControlStrings;

    let native = terminal(14, 10);
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(
        &mut screen,
        b"\x1b[?1049h\x1b[3;8r\x1b[?69h\x1b[3;9s\x1b[5;5HM",
    );
    let terminal = &mut screen.ghostty;
    let extent = Extent::new(2, 1).unwrap();
    let outside = terminal.place_at(2, 0, 4, extent);
    let id = terminal.place_at(1, 4, 4, extent);

    controls.advance(&mut screen, b"\x1b[8;5H\n");
    let frame = screen.frame();
    assert_eq!(
        frame
            .webviews
            .iter()
            .map(|view| view.row)
            .collect::<Vec<_>>(),
        [4, 3]
    );
    assert_eq!(frame.cells[3 * 14 + 4].text, "M");
    controls.advance(&mut screen, b"\x1bD\x1bE");
    assert_eq!(screen.frame().webviews[0].id, outside.as_str());
    assert!(screen.ghostty.apc_document(&id).is_none());
}

#[test]
fn ignored_or_explicit_zero_row_commands_never_reposition_anchors() {
    use crate::control_strings::ControlStrings;

    let native = terminal(14, 10);
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?1049h\x1b[5;1HM\x1b[5;1H");
    screen.ghostty.place_at(1, 0, 4, Extent::new(2, 1).unwrap());
    for command in [
        b"\x1b[1;2T".as_slice(),
        b"\x1b[1:2S",
        b"\x1b[0L",
        b"\x1b[0M",
        b"\x1b[0T",
        b"\x1b[0S",
    ] {
        for byte in command {
            controls.advance(&mut screen, std::slice::from_ref(byte));
        }
        let frame = screen.frame();
        assert_eq!(frame.webviews[0].row, 4, "{command:?}");
        assert_eq!(frame.cells[4 * 14].text, "M", "{command:?}");
    }
}

#[test]
fn alternate_width_clipping_does_not_move_the_anchor_column() {
    let mut terminal = terminal(8, 6);
    terminal.write(b"\x1b[?1049h\x1b[HabcdeXYM");
    let id = terminal.place_at(1, 7, 0, Extent::new(2, 1).unwrap());
    terminal.resize(Size::new(6, 6).unwrap()).unwrap();
    assert!(terminal.apc_document(&id).is_some());
    assert!(terminal.placements().is_empty());
    terminal.resize(Size::new(8, 6).unwrap()).unwrap();
    assert_eq!(terminal.visible_origin(), Some((7, 0)));
}

#[test]
fn an_alternate_shrink_evicts_placements_below_the_new_height() {
    let mut terminal = terminal(8, 6);
    terminal.write(b"\x1b[?1049h\x1b[H");
    let id = terminal.place_at(1, 0, 5, Extent::new(2, 1).unwrap());
    terminal.resize(Size::new(8, 4).unwrap()).unwrap();
    assert!(terminal.apc_document(&id).is_none());
    terminal.resize(Size::new(8, 6).unwrap()).unwrap();
    assert!(terminal.apc_document(&id).is_none());
}

#[test]
fn background_provenance_is_preserved_when_compositing() {
    let mut terminal = terminal(8, 6);
    // The explicit background is the same RGB as the default background.
    let bg = laztty_terminal_api::default_colors::BACKGROUND;
    let input = format!(
        "\x1b[7mI\x1b[27mN\x1b[48;2;{};{};{}mE\x1b[49mD",
        bg.r, bg.g, bg.b
    );
    terminal.write(input.as_bytes());
    let frame = terminal
        .frame(&Screen::new(Size::new(8, 6).unwrap()).unwrap())
        .unwrap();
    let [inverse, normal, explicit, reset, ..] = frame.cells.as_slice() else {
        panic!("expected viewport cells")
    };
    assert_eq!(inverse.bg, frame.default_fg);
    assert!(!inverse.default_background);
    assert!(normal.default_background);
    assert_eq!(explicit.bg, frame.default_bg);
    assert!(!explicit.default_background);
    assert_eq!(reset.bg, frame.default_bg);
    assert!(reset.default_background);
}

#[test]
fn synchronized_output_freezes_cells_geometry_and_lifecycle_in_the_middle_of_a_read() {
    use crate::control_strings::ControlStrings;

    let native = terminal(10, 6);
    let mut screen = Screen::new(Size::new(10, 6).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    let first = [
        b"A".as_slice(),
        MOUNT,
        b"\x1b[?2026h\x1b[HB\x1b[3;5H",
        PLACE,
    ]
    .concat();
    controls.advance(&mut screen, &first);
    let frame = screen.frame();
    assert_eq!(frame.cells[0].text, "A");
    assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (1, 0));
    let native = &mut screen.ghostty;
    assert_eq!(native.placements(), frame.webviews);
    let id = frame.webviews[0].id.clone();
    assert_eq!(screen.take_replies(), [b"\x1b_Oi=1,p=1;OK\x1b\\"; 2]);

    controls.advance(&mut screen, b"\x1b[?2026l\x1b[?2026h\x1b[HC");
    let frame = screen.frame();
    assert_eq!(frame.cells[0].text, "B");
    assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (4, 2));
    assert_eq!(frame.webviews[0].id, id);
    assert!(screen.ghostty.release_render_hold());
    assert_eq!(screen.frame().cells[0].text, "C");
}

#[test]
fn synchronized_output_preserves_the_fractional_row_and_its_webview_hit_geometry() {
    let terminal = terminal(10, 3);
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    screen.ghostty = terminal;
    screen.write_output(b"A");
    let id = screen.ghostty.place_at(1, 0, 0, Extent::new(2, 1).unwrap());
    screen.write_output(b"\r\nB\r\nC\r\nD");
    screen.scroll_fraction = 0.25;
    let before = screen.frame_with_overscan(true);
    assert_eq!(before.preceding.as_ref().unwrap().cells[0].text, "A");
    assert_eq!((before.webviews[0].col, before.webviews[0].row), (0, -1));
    assert_eq!(before.scroll_fraction, 0.25);

    let mut controls = crate::control_strings::ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?2026h\x1b[1;1HZ\x1b[1;5H");
    controls.advance(&mut screen, PLACE);
    let held = screen.frame_with_overscan(true);
    assert_eq!(held.preceding.as_ref().unwrap().cells[0].text, "A");
    assert_eq!(held.cells[0].text, "B");
    assert_eq!(held.scroll_fraction, 0.25);
    assert_eq!(
        screen.ghostty.placements_with_overscan(true),
        before.webviews
    );
    assert!(screen.ghostty.placements().is_empty());

    controls.advance(&mut screen, b"\x1b[?2026l");
    let committed = screen.frame_with_overscan(true);
    assert_eq!(committed.cells[0].text, "Z");
    assert_eq!(
        (committed.webviews[0].col, committed.webviews[0].row),
        (4, 0)
    );
    assert_eq!(committed.webviews[0].id, id);
}

#[test]
fn fast_viewport_capture_matches_slow_cell_oracle_across_styles_clusters_and_pages() {
    let cols = 48;
    let rows = 28;
    let mut screen = Screen::new(Size::new(cols, rows).unwrap()).unwrap();
    // Emit enough styled lines to span multiple Ghostty pages and mix styles per row,
    // plus erase-with-background (BCE), pure inverse (bg_set=false), dynamic OSC 4
    // palette overwrite, OSC 8 hyperlink / OSC 133 blank cells, wide CJK, clusters,
    // Kitty placeholders (U+10EEEE), and distinct palette/RGB colors.
    let mut seq = String::new();
    for line in 0..2400 {
        let color = 16 + (line * 7) % 216;
        seq.push_str(&format!(
            "\x1b[1;3;38;5;{color}mK{line:04}\x1b[0m \
             \x1b[7mIV\x1b[27m \
             \x1b[2;7;38;2;200;100;50;48;2;10;20;30mFI\x1b[0m \
             \x1b[4:3;58;2;255;0;128;9mUL\x1b[0m \
             \x1b[8;4;9;31mHe\u{0301}\x1b[0m \
             日本 e\u{0301} 👨‍👩‍👧 \u{10EEEE}\u{0305}\x1b[48;5;24m\x1b[K\r\n"
        ));
    }
    // Dynamic OSC 4 palette rewrite, OSC 8 hyperlink & OSC 133 blank cells, wrapped wide char (`SpacerHead`), and >8 StyleIds.
    seq.push_str("\x1b]4;1;rgb:11/22/33\x07\x1b[41m \x1b[0m");
    seq.push_str("\x1b]133;A\x07  \x1b]8;;https://example.com\x07  \x1b]8;;\x07");
    seq.push_str(&"x".repeat(usize::from(cols) - 6));
    seq.push('日');
    for idx in 0..14 {
        seq.push_str(&format!("\x1b[38;5;{}mS{idx:x}\x1b[0m", 30 + idx));
    }
    seq.push_str(" \0!\u{10EEEE}\x1b[48;2;12;34;56m \x1b[K");
    screen.write_output(seq.as_bytes());
    let screen_row = screen.ghostty.native().history_rows();
    screen
        .ghostty
        .selection_start(1, screen_row, false, crate::SelectionKind::Simple);
    screen
        .ghostty
        .selection_extend(15, screen_row + u32::from(rows) - 1, true);

    let _ = super::render::take_capture_counts();
    let frame = screen.frame_with_overscan(false);
    let (fast_rows, slow_rows) = super::render::take_capture_counts();
    assert_eq!(fast_rows, usize::from(rows));
    assert_eq!(slow_rows, 0);
    assert!(!frame.selection.is_empty());
    let (expected_cells, expected_sel) =
        super::render::capture_slow_for_test(&screen.ghostty, &screen, false)
            .expect("slow oracle capture");
    assert_eq!(*frame.cells, expected_cells);
    assert_eq!(frame.selection, expected_sel);

    // Step across scrollback history to cross multiple Ghostty pages within the viewport.
    screen.scroll_fraction = 0.5;
    for delta in [-2i32, -800, -800] {
        screen.ghostty.scroll(Scroll::Delta(delta));
        let _ = super::render::take_capture_counts();
        let scrolled = screen.frame_with_overscan(true);
        let (fast_rows, slow_rows) = super::render::take_capture_counts();
        assert_eq!(fast_rows, usize::from(rows) + 1);
        assert_eq!(slow_rows, 0);
        let (expected_scrolled, _) =
            super::render::capture_slow_for_test(&screen.ghostty, &screen, true)
                .expect("slow oracle scrolled capture");
        let preceding = scrolled.preceding.expect("overscan preceding row");
        assert_eq!(preceding.cells, expected_scrolled[..usize::from(cols)]);
        assert_eq!(*scrolled.cells, expected_scrolled[usize::from(cols)..]);
    }
}

#[test]
fn frame_clone_shares_cell_storage_until_mutated() {
    let mut screen = Screen::new(Size::new(16, 4).unwrap()).unwrap();
    screen.write_output(b"shared buffer\r\nsecond row");
    let frame = screen.frame_for_display(false);
    let ptr_before = frame.cells.as_ptr();
    let mut cloned = frame.clone();
    assert!(std::sync::Arc::ptr_eq(&frame.cells, &cloned.cells));
    assert_eq!(cloned.cells[0].text, "s");
    cloned.cells_mut()[0].text = "X".into();
    assert!(!std::sync::Arc::ptr_eq(&frame.cells, &cloned.cells));
    assert_eq!(frame.cells[0].text, "s");
    assert_eq!(cloned.cells[0].text, "X");

    // Dropping original makes `cloned` unique; `take_cells` must move without re-allocating.
    drop(frame);
    let cloned_ptr = cloned.cells.as_ptr();
    let taken = cloned.take_cells();
    assert_ne!(ptr_before, cloned_ptr);
    assert_eq!(taken.as_ptr(), cloned_ptr);
    assert_eq!(taken[0].text, "X");
}
