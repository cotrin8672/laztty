mod demand_frames;
mod multiple_cursors;
mod osc_effects;
mod resize;
mod text_sizing;

use super::*;
use crate::control_strings::ControlStrings;
use std::thread;
use std::time::Duration;

#[test]
fn published_frame_is_available_while_the_terminal_worker_is_busy() {
    let (notify, output) = mpsc::channel();
    let session = TerminalSession::test_session(
        || {
            let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
            screen.write_output(b"A");
            screen
        },
        move |_| {
            let _ = notify.send(());
        },
        crossbeam_channel::never(),
        mpsc::channel().0,
    );
    let (entered, busy) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    session.worker.schedule_update(move |screen| {
        screen.write_output(b"B");
        entered.send(()).unwrap();
        gate.recv().unwrap();
        true
    });
    busy.recv_timeout(Duration::from_secs(2)).unwrap();

    thread::scope(|scope| {
        let (done, snapshot) = mpsc::channel();
        let session = &session;
        scope.spawn(move || {
            let _ = done.send(session.snapshot());
        });
        let before = snapshot.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        assert_eq!(
            before
                .expect("frame read waited for the terminal worker")
                .cells[1]
                .text,
            ""
        );
    });
    output.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(session.snapshot().cells[1].text, "B");
}

#[test]
fn clipboard_query_is_answered_released_or_superseded_through_its_request() {
    const TIMEOUT: Duration = Duration::from_secs(2);
    let (events, requests) = mpsc::channel();
    let (write, reads) = crossbeam_channel::bounded(2);
    let (replies, received) = mpsc::channel();
    let session = TerminalSession::test_session(
        || Screen::new(Size::new(8, 2).unwrap()).unwrap(),
        move |event| {
            if let TerminalEvent::ClipboardRead(request) = event {
                let _ = events.send(request);
            }
        },
        reads,
        replies,
    );
    // The PTY read boundary falls between ESC and backslash.
    write.send(b"\x1b]52;c;?\x1b".to_vec()).unwrap();
    write.send(b"\\".to_vec()).unwrap();
    let request = requests.recv_timeout(TIMEOUT).unwrap();
    request.answer("hi".into());
    assert_eq!(
        received.recv_timeout(TIMEOUT).unwrap(),
        b"\x1b]52;c;aGk=\x1b\\"
    );

    // A denial (drop) and a superseded request release without a reply.
    write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
    drop(requests.recv_timeout(TIMEOUT).unwrap());
    write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
    let older = requests.recv_timeout(TIMEOUT).unwrap();
    write.send(b"\x1b]52;;?\x07".to_vec()).unwrap();
    let newer = requests.recv_timeout(TIMEOUT).unwrap();
    older.answer("stale".into());
    write.send(b"\x1b[5n".to_vec()).unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[0n");
    newer.answer("ok".into());
    assert_eq!(
        received.recv_timeout(TIMEOUT).unwrap(),
        b"\x1b]52;c;b2s=\x07"
    );

    // A closed pane makes the request inert without keeping its worker alive.
    write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
    let orphan = requests.recv_timeout(TIMEOUT).unwrap();
    drop(session);
    orphan.answer("closed".into());
    assert!(received.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn repaint_deadline_and_synchronized_update_timeout_wake_without_more_output() {
    for offline_apc in [false, true] {
        for mode in [FrameMode::Cache, FrameMode::OnDemand] {
            verify_repaint_deadline(offline_apc, mode);
        }
    }
}

fn verify_repaint_deadline(offline_apc: bool, mode: FrameMode) {
    let (wake, wakes) = mpsc::channel();

    let (write, reads) = crossbeam_channel::bounded(2);
    let (replies, _received) = mpsc::channel();
    let session = TerminalSession::test_session_with_frame_mode(
        move || {
            let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
            if offline_apc {
                assert!(screen.ghostty.enable_apc_v2());
                screen.write_output(b"\x1b_Oa=T,i=1,p=1,r=1,c=1,C=1,q=2;YQ==\x1b\\");
                assert_eq!(screen.ghostty.placements().len(), 1);
            }
            screen
        },
        move |_| {
            let _ = wake.send(());
        },
        reads,
        replies,
        mode,
    );
    session.set_output_refresh_rate(60);
    let next = || {
        wakes
            .recv_timeout(Duration::from_secs(2))
            .expect("frame notification");
        session.acknowledge_redraw();
        session
            .snapshot()
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>()
    };
    write.send(b"A".to_vec()).unwrap();
    assert_eq!(next(), "A");
    // Only B is visible in this read. A pending repaint must not commit C.
    write.send(b"B\x1b[?2026hC".to_vec()).unwrap();
    assert_eq!(next(), "AB");
    assert_eq!(next(), "ABC");
    write.send(b"D\x1b[?2026hE\x1b[?2026l".to_vec()).unwrap();
    assert_eq!(next(), "ABCDE");
}

#[test]
fn vt_grid_styles_history_and_replies() {
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    let (tx, rx) = mpsc::channel();
    controls.advance(&mut screen, b"\x1b]2;test title\x07\x1b[1;3;4;38;2;1;2;3m");
    for slice in "日e\u{301}".as_bytes().chunks(2) {
        controls.advance(&mut screen, slice);
    }
    controls.advance(&mut screen, b"\x1b[7mX\x1b[6n\x1b[0;4;8;9mY");
    screen.handle_events(&tx);
    let frame = screen.frame();
    assert_eq!(frame.title, "test title");
    let first = &frame.cells[0];
    assert_eq!(first.text, "日");
    assert_eq!(first.fg, Rgb { r: 1, g: 2, b: 3 });
    assert!(first.bold && first.italic && first.underline.is_some() && first.default_background);
    assert!(frame.cells[1].wide_spacer);
    assert_eq!(frame.cells[2].text, "e\u{301}");
    assert_eq!(frame.cells[3].bg, first.fg);
    assert!(!frame.cells[3].default_background);
    let concealed = &frame.cells[4];
    assert!(concealed.text.is_empty());
    assert!(concealed.underline.is_none() && !concealed.strikeout && concealed.default_background);
    assert_eq!(rx.try_recv().unwrap(), b"\x1b[1;5R");
    controls.advance(&mut screen, b"\x1b[?1049h\x1b[?2004hALT");
    assert!(screen.frame().modes.alternate_screen && screen.frame().modes.bracketed_paste);
    assert!(screen.frame().modes.alternate_scroll);
    controls.advance(&mut screen, b"\x1b[?1007l");
    assert!(!screen.frame().modes.alternate_scroll);
    controls.advance(&mut screen, b"\x1b[?1007h");
    assert!(screen.frame().modes.alternate_scroll);
    controls.advance(&mut screen, b"\x1b[?1049l\r\n1\r\n2\r\n3\r\n4");
    screen.ghostty.scroll(Scroll::Top);
    let frame = screen.frame();
    assert!(frame.scroll_offset > 0);
    assert_eq!(frame.cells[0].text, "日");
}

#[test]
fn ime_overlay_handles_hidden_cursor_wide_graphemes_and_right_margin() {
    let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"abcdefgh\x1b[1;8H\x1b[?25l");
    let mut frame = screen.frame();
    assert!(frame.cursor.is_none());
    let bg = frame.cursor_bg;
    frame.show_preedit("日本e\u{301}", 4, bg);
    assert_eq!(frame.input_position, Some((3, 0)));
    assert_eq!(frame.cells[3].text, "日");
    assert!(frame.cells[4].wide_spacer && frame.cells[5].wide);
    assert_eq!(frame.cells[7].text, "e\u{301}");
    assert_eq!(screen.frame().cells[3].text, "d");
    let mut frame = screen.frame();
    frame.show_preedit("あいうえお", 5, bg);
    assert_eq!(frame.cells[0].text, "い");
    assert_eq!(frame.cells[6].text, "お");
}

#[test]
fn ime_target_clause_uses_utf16_offsets_and_remains_visible() {
    let screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
    let mut frame = screen.frame();
    let bg = frame.cursor_bg;
    // A surrogate pair occupies two UTF-16 units; the following combining mark
    // belongs to its base, even when a reported range starts inside that cluster.
    frame.show_preedit_clause("𠮷e\u{301}天", 5, Some(3..5), bg);
    assert_eq!(frame.input_position, Some((2, 0)));
    assert!(frame.cells[..2].iter().all(|c| c.underline.is_none()));
    assert!(frame.cells[2..5].iter().all(|c| c.underline.is_some()));
    let mut frame = screen.frame();
    frame.show_preedit_clause("今日は天気がいいです", 0, Some(3..6), bg);
    assert_eq!(frame.input_position, Some((2, 0)));
    assert_eq!(frame.cells[2].text, "天");
    assert_eq!(frame.cells[6].text, "が");
    let mut frame = screen.frame();
    frame.show_preedit_clause("前あいうえおか", 0, Some(1..7), bg);
    assert_eq!(frame.input_position, Some((0, 0)));
    assert_eq!(frame.cells[0].text, "あ");
    assert_eq!(frame.cells[6].text, "え");
}

#[test]
fn configured_colors_serve_as_defaults_beneath_osc_overrides() {
    let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    let coral = Rgb {
        r: 230,
        g: 80,
        b: 70,
    };
    let background = Rgb {
        r: 20,
        g: 30,
        b: 40,
    };
    let foreground = Rgb {
        r: 180,
        g: 190,
        b: 200,
    };
    screen.configured_colors.background = Some(background);
    screen.configured_colors.foreground = Some(foreground);
    screen.configured_colors.ansi[1] = Some(coral);
    screen.configured_colors.ansi[9] = Some(foreground);
    screen.apply_ghostty_colors();
    controls.advance(&mut screen, b"\x1b[1;31mA\x1b[38;2;1;2;3mB\x1b[0mC");
    let frame = screen.frame();
    assert!(frame.cells[0].bold);
    assert_eq!(frame.cells[0].fg, coral);
    assert_eq!(frame.cells[0].bg, background);
    assert_eq!(frame.cells[1].fg, Rgb { r: 1, g: 2, b: 3 });
    assert_eq!(frame.cells[2].fg, foreground);
    controls.advance(&mut screen, b"\x1b]10;#a0b0c0\x07");
    assert_eq!(
        screen.frame().cells[2].fg,
        Rgb {
            r: 0xa0,
            g: 0xb0,
            b: 0xc0,
        }
    );
    controls.advance(&mut screen, b"\x1b]110\x07");
    assert_eq!(screen.frame().cells[2].fg, foreground);
    controls.advance(&mut screen, b"\x1b]4;1;#abcdef\x07");
    assert_eq!(
        screen.frame().cells[0].fg,
        Rgb {
            r: 0xab,
            g: 0xcd,
            b: 0xef
        }
    );
    controls.advance(&mut screen, b"\x1b]104;1\x07");
    assert_eq!(screen.frame().cells[0].fg, coral);
    assert_eq!(screen.frame().default_bg, background);
    controls.advance(&mut screen, b"\x1b]11;#102030\x07");
    assert_eq!(
        screen.frame().default_bg,
        Rgb {
            r: 16,
            g: 32,
            b: 48
        }
    );
    controls.advance(&mut screen, b"\x1b]111\x07");
    assert_eq!(screen.frame().default_bg, background);
}

#[test]
fn extended_graphemes_use_terminal_columns_across_pty_reads() {
    let cases = [
        ("e\u{301}", 1),
        ("𠮷", 2),
        ("🙂", 2),
        ("👨‍👩‍👧‍👦", 2),
        ("👩🏽‍💻", 2),
        ("👍🏽", 2),
        ("🇯🇵", 2),
        ("☀️", 2),
        ("♥︎", 1),
        ("1️⃣", 2),
        ("ｶ", 1),
        ("カ", 2),
        ("Ａ", 2),
    ];
    for (grapheme, width) in cases {
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        let (tx, rx) = mpsc::channel();
        for byte in grapheme.as_bytes() {
            controls.advance(&mut screen, &[*byte]);
        }
        controls.advance(&mut screen, b"X\x1b[6n");
        screen.handle_events(&tx);
        let frame = screen.frame();
        assert_eq!(frame.cells[0].text, grapheme, "{grapheme:?}");
        assert_eq!(frame.cells[0].wide, width == 2, "{grapheme:?}");
        assert_eq!(frame.cells[1].wide_spacer, width == 2, "{grapheme:?}");
        assert_eq!(frame.cells[width].text, "X", "{grapheme:?}");
        assert_eq!(
            rx.try_recv().expect("synchronous DSR reply missing"),
            format!("\x1b[1;{}R", width + 2).as_bytes()
        );
    }
}

#[test]
fn wide_grapheme_promoted_at_right_edge_wraps_as_one_cell_pair() {
    let mut screen = Screen::new(Size::new(5, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, "abcd☀".as_bytes());
    controls.advance(&mut screen, "️!".as_bytes());
    let frame = screen.frame();
    assert!(frame.cells[4].wide_spacer);
    assert_eq!(frame.cells[5].text, "☀️");
    assert!(frame.cells[6].wide_spacer);
    assert_eq!(frame.cells[7].text, "!");
    assert_eq!(frame.cursor.unwrap().row, 1);
}

#[test]
fn input_respects_negotiated_modes() {
    let mut mode = Screen::new(Size::new(10, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    for chunk in b"\x1b[?1004;9001h".chunks(2) {
        controls.advance(&mut mode, chunk);
    }
    assert!(mode.ghostty.native().modes().focus_reporting);
    controls.advance(&mut mode, b"\x1b[?9001$p");
    assert_eq!(mode.take_replies(), [b"\x1b[?9001;1$y"]);
    controls.advance(&mut mode, b"\x1b[?9001l\x1b[?9001$p");
    assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
    controls.advance(&mut mode, b"\x1b[?9001h\x1bc\x1b[?9001$p");
    assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
}

#[test]
fn generated_extended_palette_replaces_the_xterm_cube() {
    let background = Rgb {
        r: 0x1e,
        g: 0x1e,
        b: 0x2e,
    };
    let foreground = Rgb {
        r: 0xcd,
        g: 0xd6,
        b: 0xf4,
    };
    let mut screen = Screen::new(Size::new(4, 1).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    screen.configured_colors.background = Some(background);
    screen.configured_colors.foreground = Some(foreground);
    screen.apply_ghostty_colors();
    controls.advance(&mut screen, b"\x1b[38;5;16mA\x1b[38;5;231mB\x1b[38;5;1mC");
    let xterm = screen.frame();
    assert_eq!(xterm.cells[0].fg, Rgb { r: 0, g: 0, b: 0 });
    assert_eq!(
        xterm.cells[1].fg,
        Rgb {
            r: 255,
            g: 255,
            b: 255
        }
    );

    screen.configured_colors.generate_extended = true;
    screen.apply_ghostty_colors();
    let generated = screen.frame();
    assert_eq!(generated.cells[0].fg, background);
    assert_eq!(generated.cells[1].fg, foreground);
    // The 16 base colors stay as configured.
    assert_eq!(generated.cells[2].fg, xterm.cells[2].fg);
    // An OSC 4 override of a cube entry still wins over the generated value.
    controls.advance(&mut screen, b"\x1b]4;16;#010203\x07");
    assert_eq!(screen.frame().cells[0].fg, Rgb { r: 1, g: 2, b: 3 });
}

#[test]
fn color_scheme_change_reaches_only_programs_that_enabled_mode_2031() {
    const TIMEOUT: Duration = Duration::from_secs(2);
    let (write, reads) = crossbeam_channel::bounded(4);
    let (replies, received) = mpsc::channel();
    let session = TerminalSession::test_session(
        || Screen::new(Size::new(8, 2).unwrap()).unwrap(),
        |_| {},
        reads,
        replies,
    );
    let light = Rgb {
        r: 0xf8,
        g: 0xf8,
        b: 0xf2,
    };
    // Without mode 2031 the change is silent.
    session.set_default_colors(None, Some(light));
    session.report_color_scheme_change();
    write.send(b"\x1b[5n".to_vec()).unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[0n");

    write.send(b"\x1b[?2031h\x1b[5n".to_vec()).unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[0n");
    // The report goes out at once, after the new defaults are applied.
    session.report_color_scheme_change();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[?997;2n");
    session.set_default_colors(None, None);
    session.report_color_scheme_change();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[?997;1n");
    assert!(received.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn a_terminal_without_config_uses_the_built_in_colors() {
    use laztty_terminal_api::default_colors as d;
    let mut screen = Screen::new(Size::new(4, 1).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b[31mA\x1b[90mB\x1b[0mC");
    let frame = screen.frame();
    assert_eq!(frame.default_fg, d::FOREGROUND);
    assert_eq!(frame.default_bg, d::BACKGROUND);
    assert_eq!(frame.cells[0].fg, d::ANSI[1]);
    assert_eq!(frame.cells[1].fg, d::ANSI[8]);
    assert_eq!(frame.cells[2].fg, d::FOREGROUND);
}
