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
    let report = signed(std::process::id(), now, "argv=bnZpbQ==,LVM=,eA==");
    let mut out = std::io::stdout().lock();
    write!(out, "\x1b]7577;{report}\x1b\\").unwrap();
    out.flush().unwrap();
    std::io::stdin().read_line(&mut String::new()).unwrap();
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
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let event = ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if event.drain(|_| !lock_or_recover(&pane.owners).is_empty()) {
            break;
        }
        assert!(!terminal.exited(), "test child exited without a report");
    }
    let owners = lock_or_recover(&pane.owners);
    let record = owners.values().next().unwrap().record.as_ref().unwrap();
    assert_eq!(record.argv, ["nvim", "-S", "x"]);
    assert!(context.shell_events.try_recv().is_err());
    drop(owners);
    terminal.write(b"\r").unwrap();
}
