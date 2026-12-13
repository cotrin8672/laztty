use super::*;
use crate::session_server::{
    SessionKey, Wake, clipboard::Clipboard, dnd::DndOutbox, launch::SpawnContext,
};
use data_encoding::HEXLOWER;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::mpsc,
    time::{Duration, Instant},
};

mod exit;

pub(super) const KEY: &str = "dummy-token-replace-me";

pub(super) fn signed(pid: u32, time: u64, tail: &str) -> String {
    signed_by(KEY, pid, time, tail)
}

fn signed_by(key: &str, pid: u32, time: u64, tail: &str) -> String {
    let raw = format!("pid={pid}:time={time}:{tail}");
    let digest = Sha256::digest(format!("{raw}:{key}"));
    format!("{raw}:mac={}", HEXLOWER.encode(&digest))
}

fn wake() -> (Wake, mpsc::Receiver<Arc<super::super::OutputWake>>) {
    let (tx, rx) = mpsc::channel();
    (
        Wake::new(
            SessionKey {
                name: "test".into(),
                id: 1,
            },
            tx,
        ),
        rx,
    )
}

#[test]
fn only_eligible_local_panes_receive_independent_keys() {
    let (wake, _rx) = wake();
    for policy in [
        Policy::with_elevation(Scope::Logon, false, true, || {
            panic!("excluded before elevation check")
        }),
        Policy::with_elevation(Scope::Logon, true, false, || {
            panic!("excluded before elevation check")
        }),
        Policy::with_elevation(Scope::SshShare, true, true, || {
            panic!("excluded before elevation check")
        }),
        Policy::with_elevation(Scope::Logon, true, true, || Ok(true)),
        Policy::with_elevation(Scope::Logon, true, true, || {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }),
    ] {
        assert!(!policy.enabled());
        assert!(policy.prepare(true, wake.clone()).is_none());
    }
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    assert!(policy.enabled());
    assert!(policy.prepare(false, wake.clone()).is_none());
    let a = policy.prepare(true, wake.clone()).unwrap();
    let b = policy.prepare(true, wake).unwrap();
    assert!(a.inbox.token != b.inbox.token);
    for token in [&a.inbox.token, &b.inbox.token] {
        assert_eq!(token.len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.decode(token).unwrap().len(), 24);
    }
}

#[test]
fn persistence_observes_only_changed_choices_and_never_a_replaced_pty() {
    use super::super::persistence::{CwdSource, ExitState, OwnerKind, Relationship};
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    let (wake, ready) = wake();
    let pending = policy.prepare(true, wake.clone()).unwrap();
    let output = &pending.inbox.observation;
    policy.register(7, output);
    let pid = std::process::id();
    let inspector = Inspector::new(pid).unwrap();
    let mut owners = Owners::default();
    let mut report = |time, tail| {
        let body =
            protocol::authenticate(signed(pid, time, tail).into_bytes(), KEY.as_bytes()).unwrap();
        owners.apply(&body, time, |pid| inspector.inspect(pid));
        output.publish(owners.choice(), true);
    };
    let drain = || {
        ready.try_recv().unwrap().drain(|_| {
            assert!(policy.take_dirty());
            assert!(!policy.take_dirty());
            policy.candidates()
        })
    };
    assert!(!policy.take_dirty());
    wake.ready(); // Candidate changes must survive coalescing with terminal output.
    report(100, "argv=bnZpbQ==");
    let original = drain()[&7].clone();
    assert_eq!(original.owner_kind, OwnerKind::Root);
    assert_eq!(
        original.verification_summary.relationship,
        Relationship::Root
    );
    assert!(original.verification_summary.image.is_absolute());
    assert_eq!(original.reported_at, 100_000);
    assert_eq!(original.cwd_source, CwdSource::Default);
    assert_eq!(original.exit_state, ExitState::Running);
    assert_eq!(
        HEXLOWER
            .decode(original.record_id.as_bytes())
            .unwrap()
            .len(),
        16
    );
    let json = serde_json::to_string(original.as_ref()).unwrap();
    assert!(!json.contains(KEY) && !json.contains(&pending.inbox.token));
    report(101, "argv=bnZpbQ==");
    assert!(!policy.take_dirty() && ready.try_recv().is_err());
    assert!(Arc::ptr_eq(&original, &policy.candidates()[&7]));
    report(102, "argv=bnZpbQ==:cwd=Qzovd29yaw==");
    let changed = drain()[&7].clone();
    assert_ne!(changed.record_id, original.record_id);
    assert_eq!(changed.cwd_source, CwdSource::Reported);
    assert_eq!(
        changed.cwd.as_deref(),
        Some(std::path::Path::new("C:/work"))
    );
    report(103, "clear=1");
    assert!(drain().is_empty());
    report(103, "argv=bnZpbQ==");
    assert_ne!(drain()[&7].record_id, original.record_id);
    report(104, "argv=%%%");
    assert!(drain().is_empty());
    report(105, "argv=bnZpbQ==");
    assert!(drain().contains_key(&7));
    let next = policy.prepare(true, wake).unwrap();
    policy.register(7, &next.inbox.observation);
    assert!(drain().is_empty());
    report(106, "argv=bnZpbQ==");
    assert!(!policy.take_dirty() && policy.candidates().is_empty());
}

#[test]
fn queue_saturation_disables_only_that_generation_and_signals_once() {
    let (wake, rx) = wake();
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    let a = policy.prepare(true, wake.clone()).unwrap();
    let b = policy.prepare(true, wake).unwrap();
    a.inbox.observation.bind();
    let clear = signed_by(&a.inbox.token, 1, 100, "clear=1").into_bytes();
    for _ in 0..64 {
        a.inbox.receive(clear.clone());
    }
    for _ in 0..128 {
        a.inbox.receive(b"?".to_vec());
        a.inbox.receive(signed(1, 100, "clear=1").into_bytes());
    }
    assert!(!lock_or_recover(&a.inbox.observation.state).disabled);
    assert!(rx.try_recv().is_err());
    a.inbox.receive(clear.clone());
    rx.try_recv().unwrap().drain(|_| ());
    assert!(!policy.take_dirty(), "no record changed before saturation");
    a.inbox.receive(clear);
    assert!(rx.try_recv().is_err());
    assert!(lock_or_recover(&a.inbox.observation.state).disabled);
    assert!(!lock_or_recover(&b.inbox.observation.state).disabled);
}

#[test]
fn abandoned_launch_never_wakes_the_session() {
    let (wake, rx) = wake();
    let pending = Pending::new(KEY.into(), wake, Arc::default());
    let observation = pending.inbox.observation.clone();
    drop(pending);
    assert!(lock_or_recover(&observation.state).disabled);
    assert!(rx.try_recv().is_err());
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
    let key = std::env::var(laztty_core::RESUME_TOKEN_ENV).unwrap();
    assert_eq!(key.len(), 32);
    assert!(key != KEY);
    let pid = std::process::id();
    let first = signed_by(&key, pid, now, "argv=bnZpbQ==,LVM=,eA==");
    let update = signed_by(&key, pid, now, "argv=bnZpbQ,,5pel5pys6Kqe");
    let reject = signed_by(&key, pid, now, "argv=%%%");
    let clear = signed_by(&key, pid, now, "clear=1");
    let mut out = std::io::stdout().lock();
    if std::env::var("LAZTTY_RESUME_TEST_CHILD").unwrap() == "nested" {
        write!(
            out,
            "\r\n<\x1b]7577;{first}\x07\x1b]1337;SetUserVar=stage=b2s=\x07NESTED>\r\n"
        )
        .unwrap();
        out.flush().unwrap();
        assert_ne!(std::io::stdin().read_line(&mut String::new()).unwrap(), 0);
        return;
    }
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
    drop(out);
    // A shell job inherits the key, emits its own report, and exits without
    // clearing. Keep its parent alive while the monitor retires that record.
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "session_server::resume::tests::report_child",
            "--nocapture",
        ])
        .env("LAZTTY_RESUME_TEST_CHILD", "nested")
        .status()
        .unwrap();
    assert!(result.success());
    assert_ne!(std::io::stdin().read_line(&mut String::new()).unwrap(), 0);
}

fn report_launch(mode: &str) -> crate::session_wire::Launch {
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
        .push(("LAZTTY_RESUME_TEST_CHILD".into(), mode.into()));
    launch
}

#[test]
#[ignore = "requires the bundled ConPTY and OpenConsole beside the test executable"]
fn real_pty_reports_reach_only_the_local_receiver() {
    let mut launch = report_launch("1");
    launch.env.push(("osc7577_token".into(), KEY.into()));
    let (wake, ready) = wake();
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    let (context, argv, geometry) = SpawnContext::new(
        wake,
        "test",
        launch,
        Clipboard::default(),
        DndOutbox::default(),
        Arc::new(policy),
    )
    .unwrap();
    context.watch_shell_events(crate::session_wire::ShellEventFilter {
        user_vars: ["stage".to_owned()].into(),
        command_finished: true,
    });
    let (terminal, _, source) = context
        .start(0, argv, None, &context.directory, geometry)
        .unwrap();
    source.bind(0, &mut Default::default());
    let pane = lock_or_recover(&context.resume_policy().panes)[&0]
        .upgrade()
        .unwrap();
    assert!(laztty_core::bundled_conpty_loaded());
    // All reports share one timestamp. Finish within the 60-second freshness window.
    let deadline = Instant::now() + Duration::from_secs(40);
    let first = Some(["nvim", "-S", "x"]);
    for ((marker, expected), processed) in [
        ("<FIRST>", first),
        ("<IGNORED>", first),
        ("<UPDATE>", Some(["nvim", "", "日本語"])),
        ("<REJECT>", None),
        ("<AGAIN>", first),
        ("<CLEAR>", None),
        ("<NESTED>", first),
    ]
    .into_iter()
    .zip([1, 1, 2, 3, 4, 5, 6])
    {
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
        // The frame and monitor advance independently. Unsigned input never
        // enters the queue and therefore does not advance the monitor.
        let state = loop {
            let state = lock_or_recover(&pane.state);
            assert!(!state.disabled, "monitor disabled at {marker}");
            if state.processed >= processed {
                break state;
            }
            drop(state);
            assert!(
                Instant::now() < deadline,
                "monitor did not process {marker}"
            );
            if let Ok(event) = ready.recv_timeout(Duration::from_millis(10)) {
                event.drain(|_| ());
            }
        };
        let record = state.choice.as_ref().map(|c| &c.record);
        match (record, expected) {
            (Some(record), Some(argv)) => assert_eq!(record.argv, argv, "{marker}"),
            (None, None) => {}
            _ => panic!("unexpected candidate presence at {marker}"),
        }
        if let Some(choice) = &state.choice {
            assert_eq!(
                Some(choice.pid) != terminal.root_process_id(),
                marker == "<NESTED>"
            );
        }
        drop(state);
        let event = context.shell_events.try_recv().unwrap();
        assert_eq!(event.pane_id, 0);
        assert!(
            matches!(event.event, laztty_core::ShellEvent::UserVarSet { name, value }
            if name == "stage" && value == "ok")
        );
        assert!(context.shell_events.try_recv().is_err());
        terminal.write(b"\r").unwrap();
    }
    // The exit notification must reach the monitor even with an idle shell.
    let mut pending_exit = false;
    loop {
        let state = lock_or_recover(&pane.state);
        assert!(!state.disabled && !terminal.exited());
        let Some(choice) = &state.choice else { break };
        pending_exit |= choice.record.confirm;
        drop(state);
        ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("exited job remained selected")
            .drain(|_| ());
    }
    assert!(
        pending_exit,
        "exited job skipped the confirmation grace period"
    );
    terminal.write(b"\r").unwrap();
    // Do not race the final input with TerminalSession::drop and kill the child.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !terminal.exited() {
        ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("test child did not close the PTY")
            .drain(|_| ());
    }
    exit::recovered_shell_exit_reaches_disk_before_reaping();
    crate::session_server::tests::Harness::check_report_after_restart(report_launch("nested"));
}
