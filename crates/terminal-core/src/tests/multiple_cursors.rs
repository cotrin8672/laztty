use crate::{
    CursorShape, FrameMode, Rgb, Screen, Scroll, Size, TerminalEvent, TerminalSession,
    control_strings::ControlStrings,
};
use std::{
    fmt::Write as _,
    sync::mpsc,
    time::{Duration, Instant},
};

#[test]
fn query_support_state_colors_and_da1_preserve_fifo_across_pty_splits() {
    let stream = concat!(
        "\x1b[c",
        "\x1b[> q",
        "\x1b[>100 q",
        "\x1b[>101 q",
        "\x1b[2;4H\x1b[>1;0;2:3:5 q",
        "\x1b[>30;5:12 q\x1b[>40;2:10:20:30 q",
        "\x1b[>100 q",
        "\x1b[>101 q",
        "\x1b[c",
    )
    .as_bytes();

    let mut baseline = None;
    for chunk_size in [1, 2, 5, 17, stream.len()] {
        let mut screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for chunk in stream.chunks(chunk_size) {
            controls.advance(&mut screen, chunk);
        }
        let replies = screen.take_replies();
        assert_eq!(replies.len(), 7, "chunk_size {chunk_size}: {replies:?}");
        assert!(replies[0].starts_with(b"\x1b[?") && replies[0].ends_with(b"c"));
        assert_eq!(replies[1], b"\x1b[>0;1;2;3;29;30;40;100;101 q");
        assert_eq!(replies[2], b"\x1b[>100 q");
        assert_eq!(replies[3], b"\x1b[>101;0;0 q");
        assert_eq!(replies[4], b"\x1b[>100;1:2:4;1:3:5 q");
        assert_eq!(replies[5], b"\x1b[>101;5:12;2:10:20:30 q");
        assert_eq!(replies[6], replies[0]);
        if let Some(expected) = &baseline {
            assert_eq!(&replies, expected, "chunk_size {chunk_size}");
        }
        baseline = Some(replies);
    }
}

#[test]
fn neovim_256_parameter_command_survives_32_param_vte_limit_and_splits() {
    // Neovim emits up to 256 parameters in a single CSI > 29;2:y:x;... SP q command.
    let mut seq = String::from("\x1b[>29");
    let mut expected = Vec::new();
    for idx in 0..255u16 {
        let row = idx / 30;
        let col = idx % 30;
        let _ = write!(seq, ";2:{}:{}", row + 1, col + 1);
        expected.push((col, row));
    }
    seq.push_str(" q");
    let bytes = seq.as_bytes();

    for chunk_size in [1, 7, 31, bytes.len()] {
        let mut screen = Screen::new(Size::new(40, 10).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for chunk in bytes.chunks(chunk_size) {
            controls.advance(&mut screen, chunk);
        }
        let frame = screen.frame();
        let actual: Vec<_> = frame.extra_cursors.iter().map(|c| (c.col, c.row)).collect();
        assert_eq!(actual, expected, "chunk_size {chunk_size}");
    }
}

#[test]
fn coordinates_rectangles_bounds_and_selective_clear() {
    let mut screen = Screen::new(Size::new(6, 4).unwrap()).unwrap();
    let mut controls = ControlStrings::default();

    // Out-of-bounds pairs and inverted rectangles are ignored; valid rectangle is inclusive.
    controls.advance(
        &mut screen,
        b"\x1b[>1;2:0:1;2:1:0;2:5:1;2:1:7;4:4:2:2:3;4:2:2:3:4 q",
    );
    let coords: Vec<_> = screen
        .frame()
        .extra_cursors
        .iter()
        .map(|c| (c.col, c.row, c.shape))
        .collect();
    assert_eq!(
        coords,
        [
            (1, 1, CursorShape::Block),
            (2, 1, CursorShape::Block),
            (3, 1, CursorShape::Block),
            (1, 2, CursorShape::Block),
            (2, 2, CursorShape::Block),
            (3, 2, CursorShape::Block),
        ]
    );

    // Selectively remove one cell and one sub-rectangle.
    controls.advance(&mut screen, b"\x1b[>0;2:2:2;4:3:3:3:4 q");
    let coords: Vec<_> = screen
        .frame()
        .extra_cursors
        .iter()
        .map(|c| (c.col, c.row))
        .collect();
    assert_eq!(coords, [(2, 1), (3, 1), (1, 2)]);

    // Bare `4` covers the full screen; `0;4` clears the full screen.
    controls.advance(&mut screen, b"\x1b[>2;4 q");
    assert_eq!(screen.frame().extra_cursors.len(), 24);
    assert!(
        screen
            .frame()
            .extra_cursors
            .iter()
            .all(|c| c.shape == CursorShape::Beam)
    );
    controls.advance(&mut screen, b"\x1b[>0;4 q");
    assert!(screen.frame().extra_cursors.is_empty());
}

#[test]
fn follow_main_shape_visibility_and_color_palette_resolution() {
    let mut screen = Screen::new(Size::new(10, 4).unwrap()).unwrap();
    let mut controls = ControlStrings::default();

    // Put colored text at (2, 1) (1-based 2:3), set main cursor to steady beam, hide main cursor.
    controls.advance(
        &mut screen,
        b"\x1b[2;3H\x1b[38;2;11;22;33;48;2;44;55;66mX\x1b[6 q\x1b[?25l\x1b[>29;2:2:3 q",
    );
    let frame = screen.frame();
    assert!(frame.cursor.is_none(), "DECTCEM hides only the main cursor");
    assert_eq!(frame.extra_cursors.len(), 1);
    assert_eq!(frame.extra_cursors[0].shape, CursorShape::Beam);
    assert!(!frame.extra_cursors[0].blinking);

    // Changing main cursor to blinking underline updates shape-29 extra cursors too.
    controls.advance(&mut screen, b"\x1b[3 q");
    let frame = screen.frame();
    assert_eq!(frame.extra_cursors[0].shape, CursorShape::Underline);
    assert!(frame.extra_cursors[0].blinking);

    // Reverse video (space 1) derives colors from the underlying cell's fg/bg.
    controls.advance(&mut screen, b"\x1b[>40;1 q\x1b[>30;1 q");
    let extra = screen.frame().extra_cursors[0];
    assert_eq!(
        extra.bg,
        Rgb {
            r: 11,
            g: 22,
            b: 33
        }
    );
    assert_eq!(
        extra.fg,
        Rgb {
            r: 44,
            g: 55,
            b: 66
        }
    );

    // Palette (space 5) tracks live OSC 4 overrides; sRGB (space 2) accepts 2:r:g:b and 2::r:g:b.
    controls.advance(
        &mut screen,
        b"\x1b]4;1;#123456\x07\x1b[>40;5:1 q\x1b[>30;2::7:8:9 q",
    );
    let extra = screen.frame().extra_cursors[0];
    assert_eq!(
        extra.bg,
        Rgb {
            r: 0x12,
            g: 0x34,
            b: 0x56
        }
    );
    assert_eq!(extra.fg, Rgb { r: 7, g: 8, b: 9 });

    // Invalid color parameters leave previous colors intact.
    controls.advance(&mut screen, b"\x1b[>40;2:256:0:0 q\x1b[>30;5:300 q");
    let extra = screen.frame().extra_cursors[0];
    assert_eq!(
        extra.bg,
        Rgb {
            r: 0x12,
            g: 0x34,
            b: 0x56
        }
    );
    assert_eq!(extra.fg, Rgb { r: 7, g: 8, b: 9 });
}

#[test]
fn clear_reset_alt_screen_ed_and_ind_scroll_semantics() {
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();

    // ED 2, ED 3, ED 22 clear extras; ED 0/1 preserve them.
    for (erase, should_clear) in [
        (b"\x1b[0J".as_slice(), false),
        (b"\x1b[1J", false),
        (b"\x1b[2J", true),
        (b"\x1b[3J", true),
        (b"\x1b[22J", true),
    ] {
        controls.advance(&mut screen, b"\x1b[>1;2:2:2 q");
        controls.advance(&mut screen, erase);
        assert_eq!(
            screen.frame().extra_cursors.is_empty(),
            should_clear,
            "erase {erase:?}"
        );
    }

    // Alternate screen switches clear extras in both directions.
    controls.advance(&mut screen, b"\x1b[>1;2:2:2 q\x1b[?1049h");
    assert!(screen.frame().extra_cursors.is_empty());
    controls.advance(&mut screen, b"\x1b[>1;2:2:2 q\x1b[?1049l");
    assert!(screen.frame().extra_cursors.is_empty());

    // DECSTR and RIS clear extras and reset colors to default.
    for reset in [b"\x1b[!p".as_slice(), b"\x1bc"] {
        controls.advance(
            &mut screen,
            b"\x1b[>40;2:1:2:3 q\x1b[>30;2:4:5:6 q\x1b[>1;2:2:2 q",
        );
        controls.advance(&mut screen, reset);
        assert!(screen.frame().extra_cursors.is_empty(), "reset {reset:?}");
        controls.advance(&mut screen, b"\x1b[>101 q");
        assert_eq!(
            screen.take_replies(),
            [b"\x1b[>101;0;0 q"],
            "reset {reset:?}"
        );
    }

    // Terminal IND scroll (both ESC D and LF) keeps extra cursors at their screen
    // coordinates and never exposes them in scrollback history.
    controls.advance(
        &mut screen,
        b"\x1b[>1;2:1:2 q\x1b[3;1H\x1bD\r\nA\r\nB\r\nC\r\nD",
    );
    let live = screen.frame();
    assert_eq!(live.scroll_offset, 0);
    assert_eq!(live.extra_cursors.len(), 1);
    assert_eq!(
        (live.extra_cursors[0].col, live.extra_cursors[0].row),
        (1, 0)
    );

    screen.ghostty.scroll(Scroll::Top);
    let history = screen.frame();
    assert!(history.scroll_offset >= 3);
    assert!(
        history.extra_cursors.is_empty(),
        "extra cursors must not appear in scrollback"
    );
}

#[test]
fn querying_cursor_visibility_does_not_soft_reset_extra_cursors() {
    let mut screen = Screen::new(Size::new(6, 4).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    // DECRQM and DECSTR both end in 'p', but only CSI ! p resets the terminal.
    controls.advance(&mut screen, b"\x1b[>1;2:2:3 q\x1b[?25$p");
    let frame = screen.frame();
    assert_eq!(frame.extra_cursors.len(), 1);
    let cursor = frame.extra_cursors[0];
    assert_eq!((cursor.col, cursor.row), (2, 1));
}

#[test]
fn deferred_clear_ends_on_valid_replacement_or_loss_of_last_held_cursor() {
    let mut screen = Screen::new(Size::new(6, 4).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    // Drive the parser without a worker so no timer can commit the clear.
    controls.advance(&mut screen, b"\x1b[>29;2:2:3 q\x1b[>0 q");
    let deadline = screen.multiple_cursors.clear_deadline().unwrap();
    controls.advance(&mut screen, b"\x1b[>29;2:5:1 q"); // invalid row
    assert_eq!(screen.multiple_cursors.clear_deadline(), Some(deadline));
    controls.advance(&mut screen, b"\x1b[>29;2:2:6;2:4:3 q");
    assert_eq!(screen.multiple_cursors.clear_deadline(), None);

    controls.advance(&mut screen, b"\x1b[>0;4 q");
    let deadline = screen.multiple_cursors.clear_deadline().unwrap();
    screen.multiple_cursors.clip_to(5, 4); // drops column 6, keeps row 4
    assert_eq!(screen.multiple_cursors.clear_deadline(), Some(deadline));
    screen.multiple_cursors.clip_to(5, 3); // row 4 is now outside too
    assert_eq!(screen.multiple_cursors.clear_deadline(), None);
}

#[test]
fn neovim_clear_and_set_across_pty_splits_avoids_flash_while_preserving_intentional_clear() {
    for mode in [FrameMode::Cache, FrameMode::OnDemand] {
        verify_neovim_clear_and_set(mode);
    }
}

fn verify_neovim_clear_and_set(mode: FrameMode) {
    const TIMEOUT: Duration = Duration::from_secs(2);
    let (wake, wakes) = mpsc::channel();
    let (write, reads) = crossbeam_channel::bounded(4);
    let (replies, received) = mpsc::channel();
    // Start behind wall time so a mistaken real-clock read expires the hold immediately.
    let time = Instant::now() - Duration::from_secs(1);
    let session = TerminalSession::test_session_with_frame_mode(
        move || {
            let mut screen = Screen::new(Size::new(20, 6).unwrap()).unwrap();
            screen.multiple_cursors.set_test_clear_time(Some(time));
            screen
        },
        move |event| {
            if matches!(event, TerminalEvent::Output) {
                let _ = wake.send(());
            }
        },
        reads,
        replies,
        mode,
    );

    let extras = || -> Vec<(u16, u16)> {
        session
            .snapshot()
            .extra_cursors
            .into_iter()
            .map(|c| (c.col, c.row))
            .collect()
    };
    let next_extras = || {
        wakes.recv_timeout(TIMEOUT).expect("frame notification");
        session.acknowledge_redraw();
        extras()
    };

    write.send(b"\x1b[>29;2:2:3;2:3:3 q".to_vec()).unwrap();
    assert_eq!(next_extras(), [(2, 1), (2, 2)], "{mode:?}");

    // Put clear-all and the replacement in separate PTY reads. The FIFO query
    // reply acknowledges the clear; the worker command then runs after that read.
    write.send(b"\x1b[>0 q\x1b[>100 q".to_vec()).unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[>100 q");
    session.worker.query(|screen| {
        let cursors = &mut screen.multiple_cursors;
        let deadline = cursors.clear_deadline().expect("clear hold is armed");
        cursors.set_test_clear_time(Some(deadline - Duration::from_nanos(1)));
    });
    assert!(
        matches!(wakes.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "{mode:?}: no intermediate cleared frame within the hold"
    );
    assert_eq!(extras(), [(2, 1), (2, 2)], "{mode:?}");
    write.send(b"\x1b[>29;2:2:4;2:3:4 q".to_vec()).unwrap();
    assert_eq!(next_extras(), [(3, 1), (3, 2)], "{mode:?}");

    // Restore real time to exercise the OS wakeup. No subsequent PTY read or
    // worker command is needed for an intentional clear to reach the consumer.
    session
        .worker
        .query(|screen| screen.multiple_cursors.set_test_clear_time(None));
    write.send(b"\x1b[>0 q".to_vec()).unwrap();
    assert!(next_extras().is_empty(), "{mode:?}");
}

#[test]
fn bare_full_clear_batches_but_targeted_clear_is_immediate() {
    use crate::multiple_cursors::MultipleCursors;
    let grid = (3, 2);
    let primary = (1, 0);
    let mut cursors = MultipleCursors::default();
    cursors.set_test_clear_time(Some(Instant::now()));
    cursors.apply(b"1", grid, primary);
    assert_eq!(
        cursors.apply(b"100", grid, primary).as_deref(),
        Some(b"\x1b[>100;1:1:2 q".as_slice())
    );
    assert!(cursors.apply(b"100;", grid, primary).is_none());
    assert!(cursors.apply(b"101;0", grid, primary).is_none());

    cursors.apply(b"0;4", grid, primary);
    assert!(cursors.clear_is_held());
    assert_eq!(
        cursors.apply(b"100", grid, primary).as_deref(),
        Some(b"\x1b[>100 q".as_slice())
    );
    cursors.apply(b"2;bogus;2:2:3", grid, primary);
    assert!(!cursors.clear_is_held());
    assert_eq!(
        cursors.apply(b"100", grid, primary).as_deref(),
        Some(b"\x1b[>100;2:2:3 q".as_slice())
    );

    // Full-screen coordinates followed by another group are not the
    // special deferred-clear command, even if that group is invalid.
    cursors.apply(b"0;4;", grid, primary);
    assert!(!cursors.clear_is_held());
    assert_eq!(
        cursors.apply(b"100", grid, primary).as_deref(),
        Some(b"\x1b[>100 q".as_slice())
    );
}

#[test]
fn saturated_rectangle_does_not_drop_a_later_update_to_an_existing_cursor() {
    use crate::multiple_cursors::{MAX_EXTRA_CURSORS, MultipleCursors};
    let columns = u16::try_from(MAX_EXTRA_CURSORS + 1).unwrap();
    let grid = (columns, 1);
    let mut cursors = MultipleCursors::default();
    cursors.apply(b"1;4", grid, (0, 0));
    let update = format!("2;4:1:{columns}:1:{columns};2:1:1");
    cursors.apply(update.as_bytes(), grid, (0, 0));
    let reply = cursors.apply(b"100", grid, (0, 0)).unwrap();
    assert!(reply.starts_with(b"\x1b[>100;2:1:1;1:1:2;"));
    assert_eq!(
        reply.iter().filter(|&&b| b == b';').count(),
        MAX_EXTRA_CURSORS
    );
    assert!(reply.ends_with(format!(";1:1:{MAX_EXTRA_CURSORS} q").as_bytes()));
}
