use super::*;
use crate::{Size, WebviewChange, WebviewState, inline_anchors::InlineTicket};

const INSTANCE: &[u8] = b"0123456789abcdef0123456789abcdef";
const MOUNT: &[u8] = b"\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=1,c=2\x1b\\";

#[test]
fn program_status_reports_and_queries_wait_for_the_complete_terminator() {
    let size = Size::new(10, 2).unwrap();
    for end in [b"\x07".as_slice(), b"\x1b\\"] {
        let report = [
            b"\x1b]7501;state=working:app=cargo:progress=42".as_slice(),
            end,
        ]
        .concat();
        let query = [b"\x1b]7501;?".as_slice(), end].concat();
        let expected = [
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth"
                .as_slice(),
            end,
        ]
        .concat();
        for split in 0..report.len() {
            let mut screen = Screen::new(size).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &report[..split]);
            assert!(screen.take_replies().is_empty());
            assert_eq!(screen.program_status.summary(), None, "split {split}");
            controls.advance(&mut screen, &report[split..]);
            assert!(screen.take_replies().is_empty());
            assert_eq!(
                screen.program_status.summary().as_deref(),
                Some("Working 42% — cargo"),
                "split {split}"
            );
        }
        for split in 0..query.len() {
            let mut screen = Screen::new(size).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &query[..split]);
            assert!(screen.take_replies().is_empty(), "split {split}");
            controls.advance(&mut screen, &query[split..]);
            assert_eq!(screen.take_replies(), std::slice::from_ref(&expected));
            controls.advance(&mut screen, &expected);
            assert!(
                screen.take_replies().is_empty(),
                "an echoed reply is not a query"
            );
        }
    }
}

#[test]
fn program_status_prompt_expiry_and_reset_follow_stream_order() {
    let mut screen = Screen::new(Size::new(20, 4).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(
        &mut screen,
        b"\x1b]7501;state=done:id=build\x07\x1b]7501;state=working\x07\x1b[?1049h\x1b[!p\x1b[?1049l\x1b]133;P;k=r\x07\x1b]133;A\x1b",
    );
    assert!(screen.take_replies().is_empty());
    assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
    controls.advance(&mut screen, b"\\");
    assert_eq!(
        screen.program_status.summary().as_deref(),
        Some("Done — build")
    );
    controls.advance(
        &mut screen,
        b"\x1b]7501;state=error:id=before-reset\x07\x1bc\x1b]7501;state=idle:app=shell\x07",
    );
    assert!(screen.take_replies().is_empty());
    assert_eq!(
        screen.program_status.summary().as_deref(),
        Some("Idle — shell")
    );
    controls.advance(
        &mut screen,
        b"\x1b]7501;state=blocked:id=old\x07\x1b]133;A\x07\x1b]7501;state=working:app=next\x07",
    );
    assert!(screen.take_replies().is_empty());
    assert_eq!(
        screen.program_status.summary().as_deref(),
        Some("Working — next")
    );
}

#[test]
fn program_status_ignores_cancelled_oversized_and_malformed_sequences() {
    let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(&mut screen, b"\x1b]7501;state=working\x07");
    for sequence in [
        b"\x1b]7501;state=clear\x1b[0m".as_slice(),
        b"\x1b]7501;state=clear\x18",
        b"\x1b]7501;state=clear\x1a",
        b"\x1b]7501;state=clear:msg=Cg==\x07",
        b"\x1b]7501;?\x1b[0m",
        b"\x1b]133;A\x1b[0m",
        b"\x1b]133;A\x18",
    ] {
        for byte in sequence {
            controls.advance(&mut screen, std::slice::from_ref(byte));
            assert!(screen.take_replies().is_empty(), "{sequence:?}");
            assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
        }
    }
    let prefix = "\x1b]7501;state=blocked:future=";
    let padding = "x".repeat(4096 - prefix.len() - 2);
    let too_long = format!("{prefix}{padding}x\x1b\\");
    controls.advance(&mut screen, too_long.as_bytes());
    assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
    let within_limit = format!("{prefix}{padding}\x1b\\");
    controls.advance(&mut screen, within_limit.as_bytes());
    assert_eq!(screen.program_status.summary().as_deref(), Some("Blocked"));
}

#[test]
fn user_var_accepts_complete_bel_or_st_and_rejects_malformed_updates() {
    let mut screen = Screen::new(crate::Size::new(20, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    for byte in b"\x1b]1337;SetUserVar=key=5pel5pys\x1b" {
        controls.advance(&mut screen, std::slice::from_ref(byte));
    }
    assert!(screen.user_vars.is_empty());
    assert!(screen.shell_events.is_empty());
    controls.advance(&mut screen, b"\\");
    assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=YQ==\x1bX");
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=!!!\x07");
    assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=5pel5pys\x07");
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=\x07");
    assert_eq!(screen.user_vars.iter().next().unwrap().1, "");
    assert_eq!(
        screen.shell_events,
        ["日本", "日本", ""].map(|value| crate::ShellEvent::UserVarSet {
            name: "key".into(),
            value: value.into(),
        })
    );
}

#[test]
fn prompt_start_clears_only_the_editor_marker() {
    let mut screen = Screen::new(crate::Size::new(20, 3).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    // dHJ1ZQ== is "true".
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=IS_NVIM=dHJ1ZQ==\x07");
    controls.advance(&mut screen, b"\x1b]1337;SetUserVar=other=dHJ1ZQ==\x07");
    controls.advance(&mut screen, b"\x1b]133;A\x07");
    let names: Vec<_> = screen
        .user_vars
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["other"]);
}

#[test]
fn osc52_delivers_unicode_only_after_a_complete_terminator() {
    for (sequence, text) in [
        (b"\x1b]52;c;5pel5pys6Kqe8J+YgA==\x07".as_slice(), "日本語😀"),
        (
            b"\x1b]52;;5pel5pys6Kqe8J+YgA==\x1b\\".as_slice(),
            "日本語😀",
        ),
        (b"\x1b]52;c;\x07".as_slice(), ""),
    ] {
        for split in 0..sequence.len() {
            let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &sequence[..split]);
            assert_eq!(screen.clipboard_write, None, "split {split}");
            controls.advance(&mut screen, &sequence[split..]);
            assert_eq!(
                screen.clipboard_write.as_deref(),
                Some(text),
                "split {split}"
            );
            assert!(screen.take_replies().is_empty());
        }
    }
}

#[test]
fn osc52_query_is_held_until_the_complete_terminator_and_replies_once() {
    for (sequence, end) in [
        (b"\x1b]52;c;?\x07".as_slice(), b"\x07".as_slice()),
        (b"\x1b]52;;?\x1b\\", b"\x1b\\"),
        (b"\x1b]52;c;?\x1b\\", b"\x1b\\"),
    ] {
        for split in 0..sequence.len() {
            let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &sequence[..split]);
            assert_eq!(screen.clipboard_reads.take_new(), None, "split {split}");
            controls.advance(&mut screen, &sequence[split..]);
            assert!(
                screen.take_replies().is_empty(),
                "no reply before a decision"
            );
            let id = screen.clipboard_reads.take_new().expect("owned query");
            assert_eq!(screen.clipboard_reads.take_new(), None, "announced once");
            let reply = screen.clipboard_reads.answer(id, Some("日本語")).unwrap();
            assert_eq!(reply, [b"\x1b]52;c;5pel5pys6Kqe".as_slice(), end].concat());
            assert_eq!(screen.clipboard_reads.answer(id, Some("again")), None);
            assert_eq!(screen.clipboard_write, None);
        }
    }
}

#[test]
fn osc52_query_is_ignored_when_cancelled_or_for_other_targets() {
    let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    for sequence in [
        b"\x1b]52;c;?\x1bX".as_slice(),
        b"\x1b]52;c;?\x18",
        b"\x1b]52;p;?\x07",
        b"\x1b]52;s0;?\x1b\\",
    ] {
        for byte in sequence {
            controls.advance(&mut screen, std::slice::from_ref(byte));
        }
        assert_eq!(screen.clipboard_reads.pending(), None, "{sequence:?}");
        assert!(screen.take_replies().is_empty(), "{sequence:?}");
    }
    // A newer query supersedes an undecided one, and a denial has no reply.
    controls.advance(&mut screen, b"\x1b]52;c;?\x07\x1b]52;;?\x07");
    let newer = screen.clipboard_reads.take_new().unwrap();
    assert_eq!(screen.clipboard_reads.answer(newer - 1, Some("old")), None);
    assert_eq!(screen.clipboard_reads.answer(newer, None), None);
    assert_eq!(screen.clipboard_reads.pending(), None);
    // A full reset ends an undecided query; a later approval has no reply.
    controls.advance(&mut screen, b"\x1b]52;c;?\x07");
    let reset = screen.clipboard_reads.take_new().unwrap();
    controls.advance(&mut screen, b"\x1bc");
    assert_eq!(screen.clipboard_reads.pending(), None);
    assert_eq!(screen.clipboard_reads.answer(reset, Some("late")), None);
    assert!(screen.take_replies().is_empty());
}

#[test]
fn osc52_writes_larger_than_one_mebibyte_arrive_whole_across_pty_reads() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let text = "日本語 text\r\n".repeat(80_000);
    assert!(text.len() > 1 << 20);
    for end in [b"\x07".as_slice(), b"\x1b\\"] {
        let sequence = [
            b"\x1b]52;c;".as_slice(),
            STANDARD.encode(&text).as_bytes(),
            end,
        ]
        .concat();
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        // ConPTY reads are 16 KiB; also split between ESC and backslash.
        let (body, last) = sequence.split_at(sequence.len() - 1);
        for chunk in body.chunks(16384) {
            controls.advance(&mut screen, chunk);
            assert_eq!(screen.clipboard_write, None);
        }
        controls.advance(&mut screen, last);
        assert_eq!(screen.clipboard_write.as_deref(), Some(text.as_str()));
        assert!(screen.take_replies().is_empty());
    }
}

#[test]
fn osc52_ignores_reads_invalid_text_and_cancelled_writes() {
    let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    for sequence in [
        b"\x1b]52;c;?\x07".as_slice(),
        b"\x1b]52;p;YQ==\x07",
        b"\x1b]52;c;invalid!\x07",
        b"\x1b]52;c;/w==\x07",
        b"\x1b]52;c;YQBi\x07",
        b"\x1b]52;c;YQ==\x18",
        b"\x1b]52;c;YQ==\x1b[0m",
    ] {
        for byte in sequence {
            controls.advance(&mut screen, std::slice::from_ref(byte));
        }
        assert_eq!(screen.clipboard_write, None, "{sequence:?}");
        assert!(screen.take_replies().is_empty(), "{sequence:?}");
    }
}

#[test]
fn alternate_exit_retires_the_mount_before_reentry_across_pty_splits() {
    let output = [
        b"\x1b[?47s\x1b[?47h\x1b[2;3H".as_slice(),
        MOUNT,
        b"\x1b[?47r\x1b[?47hleft and right",
    ]
    .concat();
    let size = Size::new(20, 8).unwrap();
    let id = InlineTicket::parse(INSTANCE).unwrap();
    for split in 0..=output.len() {
        let mut screen = Screen::new(size).unwrap();
        assert!(screen.ghostty.register(id));
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, &output[..split]);
        controls.advance(&mut screen, &output[split..]);
        assert_eq!(
            screen.ghostty.state(id),
            WebviewState::Unplaced,
            "split {split}"
        );
        assert_eq!(
            screen.ghostty.take_changes(),
            [
                WebviewChange::Mounted {
                    instance: id.as_str().to_owned(),
                    rows: 1,
                    cols: 2
                },
                WebviewChange::Evicted {
                    instances: vec![id.as_str().to_owned()]
                },
            ],
            "split {split}"
        );
    }
}

#[test]
fn late_registration_retains_history_and_accepts_the_next_complete_apc() {
    let size = Size::new(24, 3).unwrap();
    let id = InlineTicket::parse(INSTANCE).unwrap();
    let mut screen = Screen::new(size).unwrap();
    let mut controls = ControlStrings::default();
    controls.advance(
        &mut screen,
        b"early output\r\nsecond\r\nthird\r\nfourth\r\n",
    );
    controls.advance(&mut screen, &MOUNT[..MOUNT.len() - 1]);
    assert!(screen.ghostty.register(id));
    assert_eq!(screen.ghostty.native().history_rows(), 2);
    controls.advance(&mut screen, b"\\");
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
    controls.advance(&mut screen, &MOUNT[..MOUNT.len() - 1]);
    assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
    controls.advance(&mut screen, b"\\");
    assert_eq!(screen.ghostty.state(id), WebviewState::Visible);
}

#[test]
fn rejected_terminators_can_start_the_other_control_string() {
    // DCS loses its reply when ESC starts OSC instead of terminating DCS.
    // The same OSC must also be discarded when ESC starts the next DCS.
    let output = b"\x1bP$qm\x1b]52;c;dGV4dA==\x1bP$qm\x1b\\";
    for split in 0..=output.len() {
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, &output[..split]);
        controls.advance(&mut screen, &output[split..]);
        assert!(screen.clipboard_write.is_none(), "split {split}");
        assert_eq!(
            screen.take_replies(),
            [b"\x1bP1$r0m\x1b\\"],
            "split {split}"
        );
    }
}

#[test]
fn reports_current_attributes_at_query_boundary_across_pty_reads() {
    let output = b"\x1b[1;4:3;38;5;200;58:2::1:2:3m\x1bP$qm\x1b\\\x1b[0m\x1bP$qm\x1b\\\x1bP$qz\x1b\\\x1bP$qm\x18";
    let mut prior = None;
    for size in [1, 7, output.len()] {
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for chunk in output.chunks(size) {
            controls.advance(&mut screen, chunk);
        }
        let replies = screen.take_replies();
        assert_eq!(replies.len(), 3, "{replies:?}");
        assert_eq!(replies[0], b"\x1bP1$r0;1;4:3;38:5:200;58:2::1:2:3m\x1b\\");
        assert_eq!(replies[1], b"\x1bP1$r0m\x1b\\");
        assert_eq!(replies[2], b"\x1bP0$r\x1b\\");
        if let Some(prior) = &prior {
            assert_eq!(&replies, prior);
        }
        prior = Some(replies);
    }
}
