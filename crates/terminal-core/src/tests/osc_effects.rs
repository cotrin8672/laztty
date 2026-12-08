use crate::{
    CommandResultMark, ProgressState, Screen, Scroll, Size, TerminalProgress,
    control_strings::ControlStrings,
};

fn progress(state: ProgressState, percent: Option<u8>) -> Option<TerminalProgress> {
    Some(TerminalProgress { state, percent })
}

fn mark(row: i32, exit_code: i32) -> CommandResultMark {
    CommandResultMark {
        col: 0,
        row,
        exit_code,
    }
}

#[test]
fn progress_updates_only_after_complete_bel_or_st() {
    for end in [b"\x07".as_slice(), b"\x1b\\"] {
        let sequence = [b"\x1b]9;4;1;56".as_slice(), end].concat();
        for split in 0..sequence.len() {
            let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &sequence[..split]);
            screen.collect_native_events();
            assert_eq!(screen.frame().progress, None, "split {split}");
            controls.advance(&mut screen, &sequence[split..]);
            assert_eq!(
                screen.frame().progress,
                progress(ProgressState::Normal, Some(56)),
                "split {split}"
            );
        }
    }
}

#[test]
fn progress_preserves_last_known_percent_until_cleared() {
    use ProgressState::{Error, Indeterminate, Normal, Paused};
    let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
    for (bytes, expected) in [
        (b"\x1b]9;4;1;56\x07".as_slice(), progress(Normal, Some(56))),
        (b"\x1b]9;4;3;99\x07", progress(Indeterminate, None)),
        (b"\x1b]9;4;4\x07", progress(Paused, Some(56))),
        (b"\x1b]9;4;2;0\x1b\\", progress(Error, Some(56))),
        (b"\x1b]9;4;4;150\x07", progress(Paused, Some(100))),
        (b"\x1b]133;A\x07", progress(Paused, Some(100))),
        (b"\x1b[!p", progress(Paused, Some(100))),
        (b"\x1b]9;4;0\x07", None),
        (b"\x1b]9;4;2\x07", progress(Error, None)),
        (b"\x1bc", None),
    ] {
        screen.write_output(bytes);
        assert_eq!(screen.frame().progress, expected, "input {bytes:?}");
    }
}

#[test]
fn cancelled_progress_keeps_the_previous_report() {
    let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b]9;4;1;24\x07");
    for bytes in [
        b"\x1b]9;4;0\x1b[0m".as_slice(),
        b"\x1b]9;4;0\x18",
        b"\x1b]9;4;0\x1a",
    ] {
        for byte in bytes {
            controls.advance(&mut screen, std::slice::from_ref(byte));
            screen.collect_native_events();
            assert_eq!(
                screen.displayed_progress(),
                progress(ProgressState::Normal, Some(24))
            );
        }
    }
}

#[test]
fn command_end_waits_for_complete_st_and_can_retry_after_cancellation() {
    let mut screen = Screen::new(Size::new(20, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b]133;A\x07PS> \x1b]133;B\x07exit -42");
    for bytes in [
        b"\x1b]133;D;7\x1b[0m".as_slice(),
        b"\x1b]133;D;7\x18",
        b"\x1b]133;D;7\x1a",
    ] {
        for byte in bytes {
            controls.advance(&mut screen, std::slice::from_ref(byte));
            screen.collect_native_events();
            assert!(screen.frame().command_results.is_empty(), "input {bytes:?}");
        }
    }
    controls.advance(&mut screen, b"\x1b]133;D;-42\x1b");
    assert!(screen.frame().command_results.is_empty());
    controls.advance(&mut screen, b"\\\r\n");
    assert_eq!(screen.frame().command_results, [mark(0, -42)]);

    controls.advance(&mut screen, b"\x1b]133;D;8\x07");
    assert_eq!(screen.frame().command_results, [mark(0, -42)]);
}

#[test]
fn implicit_or_unreported_exit_never_creates_a_result() {
    let mut screen = Screen::new(Size::new(20, 6).unwrap()).unwrap();
    screen.write_output(
        concat!(
            "\x1b]133;D;0\x07",
            "\x1b]133;A\x07> \x1b]133;D\x07\r\n",
            "\x1b]133;A\x07> \x1b]133;D\x07\r\n",
            "\x1b]133;C\x07\x1b]133;D;0\x07\r\n",
            "\x1b]133;A\x07> multi\r\n\x1b]133;P;k=s\x07>> line",
            "\x1b]133;C\x07\r\n\x1b]133;D;2\x07",
        )
        .as_bytes(),
    );
    assert_eq!(screen.frame().command_results, [mark(2, 0), mark(3, 2)]);
}

#[test]
fn history_result_follows_its_prompt_through_reflow_and_overscan() {
    let mut screen = Screen::new(Size::new(14, 3).unwrap()).unwrap();
    screen.write_output(
        concat!(
            "abcdefghij\r\n\x1b]133;A\x1b\\> run\x1b]133;B\x07\r\n",
            "\x1b]133;C\x07one\r\ntwo\r\nthree\r\n\x1b]133;D;0\x07",
        )
        .as_bytes(),
    );
    assert!(screen.frame().command_results.is_empty());
    screen.ghostty.scroll(Scroll::Top);
    assert_eq!(screen.frame().command_results, [mark(1, 0)]);

    screen.ghostty.resize(Size::new(7, 3).unwrap()).unwrap();
    screen.ghostty.scroll(Scroll::Top);
    let frame = screen.frame();
    assert_eq!(frame.command_results, [mark(2, 0)]);
    assert_eq!(frame.cells[14].text, ">");

    screen.ghostty.scroll(Scroll::Delta(-3));
    screen.scroll_fraction = 0.5;
    screen.write_output(b"\x1b[?2026h");
    let frame = screen.frame_with_overscan(true);
    assert_eq!(frame.preceding.unwrap().cells[0].text, ">");
    assert_eq!(frame.command_results, [mark(-1, 0)]);
    assert!(screen.frame().command_results.is_empty());
    screen.write_output(b"\x1b[?2026l");

    screen.write_output(b"\x1b[3J");
    screen.ghostty.scroll(Scroll::Top);
    assert!(screen.frame().command_results.is_empty());
}

#[test]
fn command_marks_leave_with_evicted_history_and_reset() {
    let mut screen = Screen::new(Size::new(20, 3).unwrap()).unwrap();
    screen.write_output(b"\x1b]133;A\x07> run\x1b]133;D;3\x07\r\n\x1b]133;A\x07> long-running");
    assert_eq!(screen.frame().command_results, [mark(0, 3)]);

    let output = b"\r\nline".repeat(11_000);
    screen.write_output(&output);
    screen.write_output(b"\x1b]133;D;7\x07");
    assert!(screen.frame().command_results.is_empty());
    screen.ghostty.scroll(Scroll::Top);
    assert!(screen.frame().command_results.is_empty());

    screen.ghostty.scroll(Scroll::Bottom);
    screen.write_output(b"\x1b]133;A\x07> run\x1b]133;D;1\x07");
    assert_eq!(screen.frame().command_results, [mark(2, 1)]);
    screen.write_output(b"\x1b]133;A\x07\x1bc\x1b]133;D;9\x07");
    assert!(screen.frame().command_results.is_empty());
}

#[test]
fn alternate_prompt_does_not_displace_the_primary_command() {
    let mut screen = Screen::new(Size::new(20, 3).unwrap()).unwrap();
    screen.write_output(b"\x1b]133;A\x07> first\x1b]133;D;0\x07\r\n\x1b]133;A\x07> fullscreen");
    screen.write_output(b"\x1b[?1049h");
    assert!(screen.frame().command_results.is_empty());
    screen.write_output(b"\x1b]133;A\x07> alternate\x1b]133;D;42\x07");
    assert_eq!(
        screen.frame().command_results.first().unwrap().exit_code,
        42
    );
    screen.write_output(b"\x1b[?1049l\x1b]133;D;2\x07");
    assert_eq!(screen.frame().command_results, [mark(0, 0), mark(1, 2)]);
}
