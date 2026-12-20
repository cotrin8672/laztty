use super::*;
use crate::Screen;

const INSTANCE: &[u8] = b"0123456789abcdef0123456789abcdef";
const MOUNT: &[u8] = b"\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=3,c=4\x1b\\";
const UNMOUNT: &[u8] = b"\x1b_Ounmount;n=0123456789abcdef0123456789abcdef\x1b\\";

impl Terminal {
    fn visible_origin(&self) -> Option<(i32, i32)> {
        self.placements()
            .first()
            .map(|anchor| (anchor.col, anchor.row))
    }
}

fn terminal(cols: u16, rows: u16) -> (Terminal, InlineTicket) {
    let mut terminal = Terminal::new(Size::new(cols, rows).unwrap()).unwrap();
    let id = InlineTicket::parse(INSTANCE).unwrap();
    assert!(terminal.register(id));
    (terminal, id)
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
        let (mut terminal, _) = terminal(10, 5);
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
    let (mut terminal, id) = terminal(10, 5);
    let without_slash = &MOUNT[..MOUNT.len() - 1];
    terminal.write(without_slash);
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
    terminal.write(b"[1;1H");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);

    let payload = &MOUNT[..MOUNT.len() - 2];
    for invalid in [
        b"\x18".as_slice(),
        b"\x1a",
        b"\x9c",
        b"\x7f\x1b\\",
        b"\x07\x1b\\",
    ] {
        terminal.write(&[payload, invalid].concat());
        assert_eq!(terminal.state(id), WebviewState::Unplaced, "{invalid:?}");
    }
    terminal.write(b"\x1b^Omount;n=0123456789abcdef0123456789abcdef,r=3,c=4\x1b\\");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn processes_mount_and_unmount_in_stream_order() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(&[MOUNT, UNMOUNT].concat());
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
    terminal.write(&[UNMOUNT, b"\x1b[2;3H", MOUNT].concat());
    assert_eq!(terminal.visible_origin(), Some((2, 1)));
    terminal.write(b"\x1b_Ounmount;n=1123456789abcdef0123456789abcdef\x1b\\");
    assert_eq!(terminal.visible_origin(), Some((2, 1)));
    terminal.write(b"\x1b_Ounmount\x1b\\");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn rejects_mounts_without_a_current_pane_registration() {
    let (mut terminal, id) = terminal(10, 5);
    let other = InlineTicket::parse(b"1123456789abcdef0123456789abcdef").unwrap();
    assert!(!terminal.register(id));
    assert!(
        terminal
            .mount(other, 0, 0, Extent::new(3, 2).unwrap())
            .is_err()
    );
    terminal.write(b"\x1b_Omount;n=1123456789abcdef0123456789abcdef,r=3,c=4\x1b\\");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);

    terminal.write(&MOUNT[..MOUNT.len() - 1]);
    assert!(terminal.remove(id));
    assert_eq!(terminal.state(id), WebviewState::Unregistered);
    terminal.write(MOUNT);
    assert!(terminal.register(id));
    terminal.write(b"\\");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn placement_clips_across_the_same_ghostty_viewport_as_the_cells() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(b"\x1b[2;3HM\x1b[2;3H");
    terminal.write(MOUNT);
    terminal.write(b"\x1b[5;1H\r\n1\r\n2\r\n3");
    assert_eq!(terminal.visible_origin(), Some((2, -2)));
    terminal.write(b"\r\n4");
    assert_eq!(terminal.state(id), WebviewState::Hidden);
    terminal.scroll(Scroll::Delta(4));
    let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
    let frame = terminal.frame(&screen).unwrap();
    let [anchor] = frame.webviews.as_slice() else {
        panic!("expected one placement")
    };
    assert_eq!((frame.scroll_offset, anchor.col, anchor.row), (4, 2, 1));
    assert_eq!(frame.cells[12].text, "M");
    terminal.clear_scrollback();
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn inactive_primary_pin_reflows_and_resumes_after_alternate_screen() {
    let (mut terminal, id) = terminal(8, 6);
    terminal.write(b"0123456789abcdef\x1b[2;4H");
    terminal.write(MOUNT);
    assert_eq!(terminal.visible_origin(), Some((3, 1)));
    terminal.write(b"\x1b[?1049h\x1b[Halt");
    assert_eq!(terminal.state(id), WebviewState::Hidden);
    terminal.resize(Size::new(6, 6).unwrap()).unwrap();
    terminal.write(b"\x1b[?1049l");
    let frame = terminal
        .frame(&Screen::new(Size::new(6, 6).unwrap()).unwrap())
        .unwrap();
    let [anchor] = frame.webviews.as_slice() else {
        panic!("expected one placement")
    };
    assert_eq!((anchor.col, anchor.row), (5, 1));
    assert_eq!(frame.cells[11].text, "b");
}

#[test]
fn alternate_pin_moves_with_output_and_is_discarded_on_exit() {
    let (mut terminal, id) = terminal(10, 8);
    terminal.write(b"\x1b[?1049h\x1b[5;4HM");
    let extent = Extent::new(4, 3).unwrap();
    terminal.mount(id, 3, 4, extent).unwrap();
    assert!(terminal.mount(id, 10, 4, extent).is_err());
    assert_eq!(terminal.visible_origin(), Some((3, 4)));
    terminal.write(b"\x1b[2S");
    assert_eq!(terminal.visible_origin(), Some((3, 2)));
    terminal.write(b"\x1b[8S");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
    terminal.mount(id, 1, 1, extent).unwrap();
    terminal.write_screen_change(b"\x1b[?1049l");
    terminal.write(b"\x1b[?1049h");
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn alternate_blank_anchor_survives_exact_clamp_until_the_next_scroll() {
    let (terminal, id) = terminal(10, 3);
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    screen.ghostty = terminal;
    screen.write_output(b"\x1b[?1049h");
    let extent = Extent::new(4, 3).unwrap();
    screen.ghostty.mount(id, 0, 2, extent).unwrap();
    screen.write_output(b"\x1b[2S");
    assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
    screen.write_output(b"\x1b[Hpaint\x1b[2K");
    assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
    screen.write_output(b"\x1b[3;1H\n");
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);

    screen.ghostty.mount(id, 0, 2, extent).unwrap();
    screen.write_output(b"\x1b[3S");
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
}

#[test]
fn alternate_anchor_above_subregion_stays_mounted_if_only_region_scrolls() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(b"\x1b[?1049h\x1b[2;5r\x1b[5;1H");
    terminal
        .mount(id, 0, 0, Extent::new(4, 3).unwrap())
        .unwrap();
    terminal.write(b"one\r\ntwo\r\nthree\r\nfour\r\n");
    assert_eq!(terminal.visible_origin(), Some((0, 0)));
}

#[test]
fn socket_mount_uses_absolute_active_coordinates_and_shares_apc_lifetime() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(b"\x1b[2;4r\x1b[?6h");
    let extent = Extent::new(4, 3).unwrap();
    terminal.mount(id, 2, 0, extent).unwrap();
    assert_eq!(terminal.visible_origin(), Some((2, 0)));
    terminal.write(UNMOUNT);
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
    terminal.write(MOUNT);
    assert_eq!(terminal.visible_origin(), Some((0, 1)));
    assert!(terminal.unmount(Some(id)));
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

fn instance(number: usize) -> InlineTicket {
    InlineTicket::parse(format!("{number:032x}").as_bytes()).unwrap()
}

#[test]
fn placement_limit_counts_hidden_primary_instances_and_allows_remounting_at_capacity() {
    let mut terminal = Terminal::new(Size::new(10, 5).unwrap()).unwrap();
    let ids: Vec<_> = (0..=MAX_PLACEMENTS).map(instance).collect();
    let extent = Extent::new(3, 2).unwrap();
    for &id in &ids {
        assert!(terminal.register(id));
    }
    for &id in &ids[..7] {
        terminal.mount(id, 1, 1, extent).unwrap();
    }
    terminal.write(b"\x1b[?1049h");
    for &id in &ids[7..MAX_PLACEMENTS] {
        terminal.mount(id, 2, 2, extent).unwrap();
    }
    assert_eq!(terminal.state(ids[0]), WebviewState::Hidden);
    assert_eq!(terminal.placements().len(), 5);
    assert!(terminal.mount(ids[MAX_PLACEMENTS], 0, 0, extent).is_err());

    terminal.mount(ids[7], 3, 3, extent).unwrap();
    let top = terminal.placements().pop().unwrap();
    assert_eq!((top.id.as_str(), top.col, top.row), (ids[7].as_str(), 3, 3));
    terminal.write(format!("\x1b_Ounmount;n={}\x1b\\", ids[6].as_str()).as_bytes());
    terminal.mount(ids[MAX_PLACEMENTS], 0, 0, extent).unwrap();

    terminal.write(b"\x1b[?1049l");
    assert_eq!(terminal.state(ids[7]), WebviewState::Unplaced);
    assert_eq!(terminal.state(ids[5]), WebviewState::Visible);
    assert_eq!(terminal.state(ids[6]), WebviewState::Unplaced);
    assert_eq!(terminal.placements().len(), 6);
}

#[test]
fn overlapping_placements_keep_mount_order_in_frames_and_failed_remounts_are_atomic() {
    let (mut terminal, first) = terminal(10, 5);
    let second = instance(2);
    assert!(terminal.register(second));
    let extent = Extent::new(3, 2).unwrap();
    terminal.mount(first, 0, 0, extent).unwrap();
    terminal.write(format!("\x1b_Omount;n={},r=2,c=3\x1b\\", second.as_str()).as_bytes());
    let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
    let frame = terminal.frame(&screen).unwrap();
    assert_eq!(frame.webviews, terminal.placements());
    assert_eq!(frame.webviews.last().unwrap().id, second.as_str());

    terminal.write(MOUNT);
    let placements = terminal.placements();
    assert_eq!(placements.last().unwrap().id, first.as_str());
    assert!(terminal.mount(second, 10, 0, extent).is_err());
    assert_eq!(terminal.placements(), placements);
    assert!(terminal.remove(second));
    assert_eq!(terminal.placements(), [placements[1].clone()]);
}

#[test]
fn removing_a_registration_does_not_cancel_a_different_pending_apc() {
    let (mut terminal, first) = terminal(10, 5);
    let second = instance(2);
    assert!(terminal.register(second));
    let mount = format!("\x1b_Omount;n={},r=2,c=3\x1b", second.as_str());
    terminal.write(mount.as_bytes());
    assert!(terminal.remove(first));
    terminal.write(b"\\");
    assert_eq!(terminal.state(second), WebviewState::Visible);

    assert!(terminal.register(first));
    terminal.write(mount.as_bytes());
    assert!(terminal.remove(second));
    assert!(terminal.register(second));
    terminal.write(b"\\");
    assert_eq!(terminal.state(second), WebviewState::Unplaced);
}

#[test]
fn alternate_discard_and_unmount_all_are_isolated_to_the_pane() {
    let (mut terminal, primary) = terminal(10, 5);
    let discarded = instance(2);
    let later = instance(3);
    let extent = Extent::new(3, 2).unwrap();
    assert!(terminal.register(discarded));
    assert!(terminal.register(later));
    terminal.mount(primary, 3, 0, extent).unwrap();

    terminal.write(b"\x1b[?1049h");
    terminal.mount(discarded, 1, 1, extent).unwrap();
    terminal.mount(later, 2, 4, extent).unwrap();
    terminal.write(b"\x1b[2S");
    assert_eq!(terminal.state(discarded), WebviewState::Unplaced);
    assert_eq!(terminal.state(later), WebviewState::Visible);
    assert_eq!(terminal.visible_origin(), Some((2, 2)));
    assert_eq!(terminal.state(primary), WebviewState::Hidden);

    let (mut other_pane, same_id) = self::terminal(10, 5);
    assert_eq!(same_id, primary);
    other_pane.mount(same_id, 0, 0, extent).unwrap();
    terminal.write(b"\x1b_Ounmount\x1b\\\x1b[?1049l");
    assert_eq!(terminal.state(primary), WebviewState::Unplaced);
    assert_eq!(terminal.state(later), WebviewState::Unplaced);
    assert!(terminal.placements().is_empty());
    assert_eq!(other_pane.state(same_id), WebviewState::Visible);
}

#[test]
fn lifecycle_preserves_mount_unmount_remount_in_one_read() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(&[MOUNT, UNMOUNT, MOUNT].concat());
    let instance = id.as_str().to_owned();
    let mounted = WebviewChange::Mounted {
        instance: instance.clone(),
        rows: 3,
        cols: 4,
    };
    assert_eq!(
        terminal.take_changes(),
        [
            mounted.clone(),
            WebviewChange::Unmounted {
                instance: Some(instance)
            },
            mounted,
        ]
    );
    assert!(terminal.take_changes().is_empty());
}

#[test]
fn lifecycle_reports_explicit_all_and_retirements_separately() {
    let (mut terminal, id) = terminal(10, 5);
    terminal.write(b"\x1b[?1049h");
    terminal.write(MOUNT);
    terminal.take_changes();
    terminal.write(b"\x1b[?1049l");
    assert_eq!(
        terminal.take_changes(),
        [WebviewChange::Evicted {
            instances: vec![id.as_str().to_owned()]
        }]
    );
    terminal.write(MOUNT);
    terminal.take_changes();
    terminal.write(b"\x1b_Ounmount\x1b\\");
    assert_eq!(
        terminal.take_changes(),
        [WebviewChange::Unmounted { instance: None }]
    );
}

#[test]
fn lifecycle_overflow_preserves_epoch_breaks_for_published_pages_only() {
    let (mut terminal, first) = terminal(10, 5);
    let second = instance(2);
    assert!(terminal.register(second));
    let extent = Extent::new(3, 2).unwrap();
    terminal.mount(first, 0, 0, extent).unwrap();
    terminal.mount(second, 0, 0, extent).unwrap();
    terminal.take_changes();
    assert!(terminal.unmount(Some(first)));
    for _ in 1..MAX_PENDING_CHANGES {
        terminal.mount(first, 0, 0, extent).unwrap();
    }
    assert_eq!(
        terminal.take_changes(),
        [
            WebviewChange::Unmounted {
                instance: Some(first.as_str().to_owned())
            },
            WebviewChange::Mounted {
                instance: second.as_str().to_owned(),
                rows: 2,
                cols: 3
            },
            WebviewChange::Mounted {
                instance: first.as_str().to_owned(),
                rows: 2,
                cols: 3
            },
        ]
    );
}

#[test]
fn compaction_does_not_split_child_eviction_from_unmount_all() {
    use crate::{AnchorKind, RelativeTo, SurfaceLayout};
    let (mut terminal, root) = terminal(10, 5);
    let child = instance(2);
    assert!(terminal.register(child));
    let size = Extent::new(1, 1).unwrap();
    terminal.mount(root, 0, 0, size).unwrap();
    terminal
        .mount_with(
            child,
            AnchorKind::Relative(RelativeTo {
                parent: root,
                col: 0,
                row: 0,
            }),
            size,
            SurfaceLayout::default(),
        )
        .unwrap();
    terminal.take_changes();
    for _ in 1..MAX_PENDING_CHANGES {
        terminal.mount(root, 0, 0, size).unwrap();
    }
    assert!(terminal.unmount(None));
    assert_eq!(
        terminal.take_changes(),
        [
            WebviewChange::Evicted {
                instances: vec![child.as_str().to_owned()]
            },
            WebviewChange::Unmounted { instance: None },
        ]
    );
}

#[test]
fn alternate_line_edits_move_only_anchors_inside_the_scroll_margins() {
    use crate::control_strings::ControlStrings;

    let (mut native, outside) = terminal(10, 10);
    let moved = instance(2);
    let evicted = instance(3);
    assert!(native.register(moved));
    assert!(native.register(evicted));
    let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
    let terminal = &mut screen.ghostty;
    let extent = Extent::new(3, 2).unwrap();
    terminal.mount(outside, 0, 0, extent).unwrap();
    terminal.mount(moved, 0, 4, extent).unwrap();
    terminal.mount(evicted, 0, 7, extent).unwrap();
    terminal.take_changes();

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
    let terminal = &mut screen.ghostty;
    assert_eq!(
        terminal.take_changes(),
        [WebviewChange::Evicted {
            instances: vec![evicted.as_str().to_owned()]
        }]
    );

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

    let (mut native, id) = terminal(10, 10);
    native.write(b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
    native.mount(id, 0, 4, Extent::new(3, 2).unwrap()).unwrap();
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

    let (mut native, id) = terminal(10, 10);
    let outside = instance(2);
    assert!(native.register(outside));
    native.write(b"\x1b[?1049h\x1b[3;8r\x1b[3;1HM");
    let extent = Extent::new(3, 2).unwrap();
    native.mount(outside, 0, 1, extent).unwrap();
    native.mount(id, 0, 2, extent).unwrap();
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
    assert_eq!(screen.frame().webviews[0].id, outside.as_str());
}

#[test]
fn primary_partial_insert_delete_carry_actual_native_text_under_the_view() {
    use crate::control_strings::ControlStrings;

    let (native, id) = terminal(14, 10);
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[3;8r\x1b[5;5HM");
    screen
        .ghostty
        .mount(id, 4, 4, Extent::new(2, 1).unwrap())
        .unwrap();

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
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
}

#[test]
fn alternate_linefeed_inside_left_right_margins_carries_only_affected_cells() {
    use crate::control_strings::ControlStrings;

    let (mut native, id) = terminal(14, 10);
    let outside = instance(2);
    assert!(native.register(outside));
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(
        &mut screen,
        b"\x1b[?1049h\x1b[3;8r\x1b[?69h\x1b[3;9s\x1b[5;5HM",
    );
    let terminal = &mut screen.ghostty;
    let extent = Extent::new(2, 1).unwrap();
    terminal.mount(outside, 0, 4, extent).unwrap();
    terminal.mount(id, 4, 4, extent).unwrap();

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
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
}

#[test]
fn ignored_or_explicit_zero_row_commands_never_reposition_anchors() {
    use crate::control_strings::ControlStrings;

    let (native, id) = terminal(14, 10);
    let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?1049h\x1b[5;1HM\x1b[5;1H");
    screen
        .ghostty
        .mount(id, 0, 4, Extent::new(2, 1).unwrap())
        .unwrap();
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
    let (mut terminal, id) = terminal(8, 6);
    terminal.write(b"\x1b[?1049h\x1b[HabcdeXYM");
    terminal
        .mount(id, 7, 0, Extent::new(2, 1).unwrap())
        .unwrap();
    terminal.take_changes();
    terminal.resize(Size::new(6, 6).unwrap()).unwrap();
    assert_eq!(terminal.state(id), WebviewState::Hidden);
    assert!(terminal.placements().is_empty());
    assert!(terminal.take_changes().is_empty());
    terminal.resize(Size::new(8, 6).unwrap()).unwrap();
    assert_eq!(terminal.visible_origin(), Some((7, 0)));
    assert!(terminal.take_changes().is_empty());
}

#[test]
fn an_alternate_shrink_evicts_placements_below_the_new_height() {
    let (mut terminal, id) = terminal(8, 6);
    terminal.write(b"\x1b[?1049h\x1b[H");
    terminal
        .mount(id, 0, 5, Extent::new(2, 1).unwrap())
        .unwrap();
    terminal.take_changes();
    terminal.resize(Size::new(8, 4).unwrap()).unwrap();
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
    assert_eq!(
        terminal.take_changes(),
        [WebviewChange::Evicted {
            instances: vec![id.as_str().to_owned()]
        }]
    );
    terminal.resize(Size::new(8, 6).unwrap()).unwrap();
    assert_eq!(terminal.state(id), WebviewState::Unplaced);
}

#[test]
fn background_provenance_is_preserved_when_compositing() {
    let (mut terminal, _) = terminal(8, 6);
    terminal.write(b"\x1b[7mI\x1b[27mN\x1b[48;2;20;22;26mE\x1b[49mD");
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

    let (native, id) = terminal(10, 6);
    let mut screen = Screen::new(Size::new(10, 6).unwrap()).unwrap();
    screen.ghostty = native;
    let mut controls = ControlStrings::default();
    let first = [
        b"A".as_slice(),
        MOUNT,
        b"\x1b[?2026h\x1b[HB\x1b[3;5H",
        UNMOUNT,
        MOUNT,
    ]
    .concat();
    controls.advance(&mut screen, &first);
    let frame = screen.frame();
    assert_eq!(frame.cells[0].text, "A");
    assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (1, 0));
    let native = &mut screen.ghostty;
    assert_eq!(native.placements(), frame.webviews);
    let instance = id.as_str().to_owned();
    let mounted = WebviewChange::Mounted {
        instance: instance.clone(),
        rows: 3,
        cols: 4,
    };
    assert_eq!(native.take_changes(), std::slice::from_ref(&mounted));

    controls.advance(&mut screen, b"\x1b[?2026l\x1b[?2026h\x1b[HC");
    let frame = screen.frame();
    assert_eq!(frame.cells[0].text, "B");
    assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (4, 2));
    let native = &mut screen.ghostty;
    assert_eq!(
        native.take_changes(),
        [
            WebviewChange::Unmounted {
                instance: Some(instance)
            },
            mounted
        ]
    );
    assert!(native.release_render_hold());
    assert_eq!(screen.frame().cells[0].text, "C");
}

#[test]
fn synchronized_output_preserves_the_fractional_row_and_its_webview_hit_geometry() {
    let (terminal, id) = terminal(10, 3);
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    screen.ghostty = terminal;
    screen.write_output(b"A");
    screen
        .ghostty
        .mount(id, 0, 0, Extent::new(2, 1).unwrap())
        .unwrap();
    screen.write_output(b"\r\nB\r\nC\r\nD");
    screen.scroll_fraction = 0.25;
    let before = screen.frame_with_overscan(true);
    assert_eq!(before.preceding.as_ref().unwrap().cells[0].text, "A");
    assert_eq!((before.webviews[0].col, before.webviews[0].row), (0, -1));
    assert_eq!(before.scroll_fraction, 0.25);

    let mut controls = crate::control_strings::ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[?2026h\x1b[1;1HZ\x1b[1;5H");
    controls.advance(&mut screen, UNMOUNT);
    controls.advance(&mut screen, MOUNT);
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
