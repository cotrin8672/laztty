use super::*;
use crate::session_server::persistence::{ExitState, OwnerKind};

fn with_job() -> (Policy, Pending, Owners) {
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    let pending = policy.prepare(true, wake().0).unwrap();
    let output = &pending.inbox.observation;
    policy.register(7, output);
    let pid = std::process::id();
    let body =
        protocol::authenticate(signed(pid, 100, "argv=YQ==").into_bytes(), KEY.as_bytes()).unwrap();
    let mut owners = Owners::default();
    owners.apply(&body, 100, |pid| {
        let mut identity = Inspector::new(pid)?.inspect(pid)?;
        identity.ancestry.insert(0, pid + 1);
        Ok(identity)
    });
    output.publish(owners.choice(), true);
    assert!(policy.take_dirty());
    assert_eq!(policy.candidates()[&7].owner_kind, OwnerKind::Job);
    (policy, pending, owners)
}

#[test]
fn a_live_job_cannot_extend_the_root_exit_deadline() {
    let (policy, pending, owners) = with_job();
    let output = &pending.inbox.observation;
    assert!(policy.can_reap(8));
    let now = Instant::now();
    assert_eq!(output.root_exit(now), Some(Duration::from_secs(2)));
    assert!(policy.take_dirty());
    let pending_exit = policy.candidates()[&7].clone();
    assert_eq!(pending_exit.exit_state, ExitState::ExitPending);
    output.publish(owners.choice(), false);
    assert!(!policy.take_dirty());
    assert!(Arc::ptr_eq(&pending_exit, &policy.candidates()[&7]));
    assert_eq!(
        output.root_exit(now + Duration::from_millis(1999)),
        Some(Duration::from_millis(1))
    );
    assert_eq!(output.root_exit(now + Duration::from_secs(2)), None);
    assert!(policy.take_dirty());
    assert!(policy.can_reap(7));
    assert!(policy.candidates().is_empty());
}

#[test]
fn clear_close_and_overflow_override_the_exit_grace() {
    for action in ["clear", "close", "overflow"] {
        let (policy, pending, owners) = with_job();
        let output = &pending.inbox.observation;
        assert!(!policy.can_reap(7));
        assert!(policy.take_dirty());
        match action {
            "clear" => output.publish(None, true),
            "close" => policy.forget(7),
            _ => {
                let clear = signed_by(&pending.inbox.token, 1, 100, "clear=1").into_bytes();
                for _ in 0..65 {
                    pending.inbox.receive(clear.clone());
                }
            }
        }
        assert!(policy.take_dirty(), "{action}");
        output.publish(owners.choice(), false);
        assert!(policy.candidates().is_empty(), "{action}");
        assert!(policy.can_reap(7));
    }
}

#[test]
fn disconnected_inbox_keeps_the_candidate_and_wakes_reaping_at_expiry() {
    let policy = Policy::with_elevation(Scope::Logon, true, true, || Ok(false));
    let (wake, ready) = wake();
    let Pending { inbox, rx } = policy.prepare(true, wake).unwrap();
    let output = inbox.observation.clone();
    policy.register(7, &output);
    let pid = std::process::id();
    let inspector = Inspector::new(pid).unwrap();
    let worker = thread::spawn(move || monitor(rx, inspector, &output, Default::default()));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    inbox.receive(signed_by(&inbox.token, pid, now, "argv=YQ==").into_bytes());
    let next = || {
        ready
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .drain(|_| policy.candidates())
    };
    let running = next()[&7].clone();
    drop(inbox);
    let pending = next()[&7].clone();
    assert_eq!(pending.record_id, running.record_id);
    assert_eq!(pending.exit_state, ExitState::ExitPending);
    assert!(!policy.can_reap(7));
    assert!(next().is_empty());
    assert!(policy.can_reap(7));
    worker.join().unwrap();
}

// Called from the bundled ConPTY test. The first output of the restored
// shell is its report. It exits on Enter without emitting a clear.
pub(super) fn recovered_shell_exit_reaches_disk_before_reaping() {
    use crate::{
        session_server::{
            persistence::Store,
            tests::{Harness, launch_fixture},
        },
        session_wire::{Command, Input},
    };
    use laztty_core::{Key, Modifiers};
    use laztty_session::Multiplexer;

    const NAME: &str = "resume-root-exit";
    let root = tempfile::tempdir().unwrap();
    let mut h = Harness::new();
    h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
    let store = h.server.store.as_ref().unwrap();
    let mut launch = launch_fixture(vec![
        std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap(),
        "--exact".into(),
        "session_server::resume::tests::report_child".into(),
        "--nocapture".into(),
    ]);
    launch.argv.clear();
    launch.program_resume = true;
    launch
        .env
        .push(("LAZTTY_RESUME_TEST_CHILD".into(), "nested".into()));
    let mux = Multiplexer::new((), launch.grid, launch.cwd.clone().into(), "old".into());
    let pane = mux.active_id();
    let layout = mux
        .snapshot((mux.tab_at(0).unwrap(), pane), |_, _| ())
        .validate()
        .unwrap();
    let mut view = Some(
        h.server
            .open_session(
                NAME.into(),
                launch,
                |name| Ok((Some(layout), Some(store.create(name)?))),
                true,
            )
            .unwrap(),
    );

    // A report may race installation of the shell. The synchronous install
    // save and the asynchronous report writer both have to reach the index.
    let wait_saved = |expected| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let saved = store.saved(NAME);
            let layout = saved
                .layout
                .expect("reaped before persisting the final report");
            assert_eq!(layout.panes.len(), 1);
            let leaf = &layout.panes[0];
            assert_eq!(leaf.id, pane);
            if let Some(record) = &leaf.data.resume
                && record.exit_state == expected
            {
                assert_eq!(record.owner_kind, OwnerKind::Root);
                assert_eq!(record.argv, ["nvim", "-S", "x"]);
                return (saved.saved_generation, record.record_id.clone());
            }
            assert!(Instant::now() < deadline, "no saved {expected:?} candidate");
            h.receive(deadline.min(Instant::now() + Duration::from_millis(25)));
        }
    };
    let running = wait_saved(ExitState::Running);
    let before_exit = Instant::now();
    h.command(
        &mut view,
        None,
        Command::Input {
            pane,
            input: Input::Key(Key::Enter, Modifiers::default()),
            follow_selection: false,
        },
    );
    drop(view);
    let pending = wait_saved(ExitState::ExitPending);
    assert!(pending.0 > running.0);
    assert_eq!(pending.1, running.1);
    assert!(h.server.get(NAME).is_ok());

    // No manual close, output polling, or second command may be needed.
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.server.get(NAME).is_ok() {
        assert!(
            h.receive(deadline),
            "root exit did not wake automatic reaping"
        );
    }
    assert!(before_exit.elapsed() >= Duration::from_secs(2));
    let deleted = store.saved(NAME);
    assert!(deleted.saved_generation > pending.0);
    assert!(deleted.layout.is_none());
}
