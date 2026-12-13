use super::*;
use crate::session_server::{
    SessionKey, Wake, clipboard::Clipboard, dnd::DndOutbox, launch::SpawnContext,
};
use data_encoding::HEXLOWER;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const KEY: &str = "dummy-token-replace-me";

fn signed(pid: u32, time: u64, tail: &str) -> String {
    let raw = format!("pid={pid}:time={time}:{tail}");
    let digest = Sha256::digest(format!("{raw}:{KEY}"));
    format!("{raw}:mac={}", HEXLOWER.encode(&digest))
}

fn receiver() -> Receiver {
    Receiver {
        token: KEY.into(),
        owners: Mutex::default(),
    }
}

#[test]
fn only_valid_changes_notify_and_clear_prevents_replay() {
    let pane = receiver();
    let apply = |pid, time, tail| pane.apply(signed(pid, time, tail).as_bytes(), 100);
    let report = "argv=bnZpbQ==";
    assert!(apply(1, 99, report));
    assert!(apply(2, 99, report));
    assert!(!apply(1, 100, report));
    assert!(!apply(1, 99, "clear=1"));
    assert!(!pane.apply(b"pid=1:time=100:clear=1", 100));
    assert!(apply(1, 101, "clear=1"));
    assert!(!apply(1, 100, report));
    assert!(apply(1, 101, report));
    assert!(apply(1, 102, "argv=%%%"));
    assert!(!apply(1, 101, report));
    let owners = lock_or_recover(&pane.owners);
    assert!(owners[&1].record.is_none());
    assert_eq!(owners[&2].record.as_ref().unwrap().argv, ["nvim"]);
}

#[test]
fn stale_tombstones_make_room_without_evicting_active_owners() {
    let pane = receiver();
    for pid in 1..=MAX_OWNERS as u32 {
        let body = signed(pid, 100, if pid == 1 { "argv=YQ==" } else { "clear=1" });
        pane.apply(body.as_bytes(), 100);
    }
    assert!(!pane.apply(signed(1000, 100, "argv=Yg==").as_bytes(), 100));
    assert!(pane.apply(signed(1000, 161, "argv=Yg==").as_bytes(), 161));
    let owners = lock_or_recover(&pane.owners);
    assert_eq!(owners.len(), 2);
    assert!(owners[&1].record.is_some());
}

// Keep real identifiers and secrets out of fixtures. The child sends an
// authenticated test report using the same terminal output path as a TUI.
#[test]
fn report_child() {
    if std::env::var_os("LAZTTY_RESUME_TEST_CHILD").is_none() {
        return;
    }
    use windows_sys::Win32::System::Console::{
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetStdHandle,
        STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    // SAFETY: Only the test child's console output mode is changed.
    let ok = unsafe {
        SetConsoleMode(
            GetStdHandle(STD_OUTPUT_HANDLE),
            ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        )
    };
    assert_ne!(ok, 0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let pid = std::process::id();
    let first = signed(pid, now, "argv=bnZpbQ==,LVM=,eA==");
    let update = signed(pid, now, "argv=bnZpbQ,,5pel5pys6Kqe");
    let reject = signed(pid, now, "argv=%%%");
    let clear = signed(pid, now, "clear=1");
    let mut out = std::io::stdout().lock();
    for (marker, body, end) in [
        ("FIRST", first.as_str(), "\x07"),
        ("IGNORED", "?", "\x1b\\"),
        ("UPDATE", update.as_str(), "\x1b\\"),
        ("REJECT", reject.as_str(), "\x07"),
        ("AGAIN", first.as_str(), "\x1b\\"),
        ("CLEAR", clear.as_str(), "\x07"),
    ] {
        write!(
            out,
            "\r\n<\x1b]7577;{body}{end}\x1b]1337;SetUserVar=stage=b2s=\x07{marker}>\r\n"
        )
        .unwrap();
        out.flush().unwrap();
        // Only proceed when the parent has observed this stage in the rendered frame.
        assert_ne!(std::io::stdin().read_line(&mut String::new()).unwrap(), 0);
    }
}

#[test]
#[ignore = "requires the bundled ConPTY and OpenConsole beside the test executable"]
fn real_pty_reports_reach_only_the_local_receiver() {
    let mut launch = crate::session_server::tests::launch_fixture(vec![
        std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap(),
        "--exact".into(),
        "session_server::resume::tests::report_child".into(),
        "--nocapture".into(),
    ]);
    launch
        .env
        .push(("LAZTTY_RESUME_TEST_CHILD".into(), "1".into()));
    let (sender, ready) = mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "test".into(),
            id: 1,
        },
        sender,
    );
    let (context, argv, geometry) = SpawnContext::new(
        wake,
        "test",
        launch,
        Clipboard::default(),
        DndOutbox::default(),
    )
    .unwrap();
    context.watch_shell_events(crate::session_wire::ShellEventFilter {
        user_vars: ["stage".to_owned()].into(),
        command_finished: true,
    });
    let pane = Arc::new(receiver());
    let (terminal, _, source) = context
        .start_with_receiver(
            0,
            argv,
            None,
            &context.directory,
            geometry,
            Some(pane.clone()),
        )
        .unwrap();
    source.bind(0);
    assert!(laztty_core::bundled_conpty_loaded());
    // All reports share one timestamp. Finish within the 60-second freshness window.
    let deadline = Instant::now() + Duration::from_secs(40);
    let first = Some(["nvim", "-S", "x"]);
    for (marker, expected) in [
        ("<FIRST>", first),
        ("<IGNORED>", first),
        ("<UPDATE>", Some(["nvim", "", "日本語"])),
        ("<REJECT>", None),
        ("<AGAIN>", first),
        ("<CLEAR>", None),
    ] {
        loop {
            let text: String = terminal
                .snapshot()
                .cells
                .iter()
                .map(|c| c.text.as_str())
                .collect();
            assert!(!text.contains(":mac="), "resume payload reached the screen");
            if text.contains(marker) {
                break;
            }
            assert!(!terminal.exited(), "test child exited before {marker}");
            ready
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("missing {marker} in {text:?}"))
                .drain(|_| ());
        }
        let owners = lock_or_recover(&pane.owners);
        assert_eq!(owners.len(), 1, "{marker}");
        let record = owners.values().next().unwrap().record.as_ref();
        match (record, expected) {
            (Some(record), Some(argv)) => assert_eq!(record.argv, argv, "{marker}"),
            (None, None) => {}
            _ => panic!("unexpected candidate presence at {marker}"),
        }
        drop(owners);
        let event = context.shell_events.try_recv().unwrap();
        assert_eq!(event.pane_id, 0);
        assert!(
            matches!(event.event, laztty_core::ShellEvent::UserVarSet { name, value }
            if name == "stage" && value == "ok")
        );
        assert!(context.shell_events.try_recv().is_err());
        terminal.write(b"\r").unwrap();
    }
    // Do not race the final input with TerminalSession::drop and kill the child.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !terminal.exited() {
        ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("test child did not close the PTY")
            .drain(|_| ());
    }
}
