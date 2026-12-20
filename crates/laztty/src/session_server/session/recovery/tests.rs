use super::*;
use crate::session_server::{
    Access, SessionKey, Wake,
    tests::{fixture, frame_rows},
};
use crate::session_wire::Command;
use laztty_session::Multiplexer;
use std::time::{Duration, Instant};

// Drive the worker at the boundary between reserving a slot and delivering
// its result, so close, detach and retry are independent of scheduler timing.
pub(in crate::session_server::session) fn paused() -> Session {
    let cwd = std::env::current_dir().unwrap();
    let mut mux = Multiplexer::new((), (80, 24), cwd.clone(), "old".into());
    mux.add_tab((), cwd, "other".into());
    let layout = mux
        .snapshot((mux.tab_at(0).unwrap(), 0), |_, _| ())
        .validate()
        .unwrap();
    let key = SessionKey {
        name: "paused".into(),
        id: 1,
    };
    let mut launch = fixture();
    launch.argv.clear();
    Session::open(
        Wake::new(key, mpsc::channel().0),
        "test".into(),
        launch,
        crate::session_server::session::Services {
            clipboard: Default::default(),
            offline_apc: false,
            resume: crate::session_server::resume::Policy::with_elevation(
                crate::session_pipe::Scope::Logon,
                false,
                false,
                || Ok(false),
            ),
        },
        Some(layout),
        None,
        true,
    )
    .unwrap()
}

fn take(session: &Session) -> Option<(PaneId, PreparedShell)> {
    session.lock_live().as_mut()?.next_shell()
}

pub(in crate::session_server::session) fn command(session: &Session, command: Command) {
    let revision = session.lock_live().as_ref().unwrap().layout_revision;
    session.command(1, Some(revision), None, command).unwrap();
}

#[test]
fn panicking_launch_only_fails_its_pane_and_the_worker_can_retry() {
    let session = Arc::new(paused());
    session
        .lock_live()
        .as_ref()
        .unwrap()
        .launch
        .panic_next_shell();
    session.prepare_recovery().unwrap();
    session.attach(1, true, Access::Owner).unwrap();
    let wake = session.view_wake(1).unwrap();
    let wait = |ready: fn(&Live) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let seen = wake.seq();
            if ready(session.lock_live().as_ref().unwrap()) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "workspace launcher stopped making progress"
            );
            wake.wait_timeout(seen, deadline.saturating_duration_since(Instant::now()));
        }
    };
    wait(|live| {
        live.recovery.as_ref().is_some_and(|r| {
            r.state(0) == DormantState::Failed && r.state(1) == DormantState::Waiting
        })
    });
    // The very same worker must launch the second tab, then accept a retry
    // of the first. The test never calls the launch or completion helpers.
    for id in [1, 0] {
        command(&session, Command::FocusPane(id));
        wait(|live| live.mux.terminal(live.last.pane).is_some());
    }
    assert!(session.lock_live().as_ref().unwrap().recovery.is_none());
    session.close().unwrap();
}

#[test]
fn retry_requires_explicit_selection_and_never_duplicates_a_pending_launch() {
    let session = paused();
    assert!(take(&session).is_none());
    session.attach(1, true, Access::Owner).unwrap();
    command(&session, Command::FocusPane(0));
    let (pane, _) = take(&session).unwrap();
    assert_eq!(pane, 0);
    command(&session, Command::FocusPane(0));
    assert!(take(&session).is_none());
    // Installation failure after claiming a direct Job must not mark
    // the retry shell as a Job and launch yet another shell on exit.
    session
        .lock_live()
        .as_mut()
        .unwrap()
        .programs
        .jobs
        .insert(0);
    session.complete_shell(0, Err(anyhow::anyhow!("failed start")));
    assert!(
        session
            .lock_live()
            .as_ref()
            .unwrap()
            .programs
            .jobs
            .is_empty()
    );
    assert!(take(&session).is_none());
    session.detach(1);
    session.attach(1, true, Access::Owner).unwrap();
    assert!(take(&session).is_none());
    command(&session, Command::FocusPane(0));
    let (pane, shell) = take(&session).unwrap();
    assert_eq!(pane, 0);
    assert!(take(&session).is_none());
    command(
        &session,
        Command::Resize {
            grid: (60, 17),
            cell_px: (8, 16),
        },
    );
    let revision = session.lock_live().as_ref().unwrap().layout_revision;
    session.complete_shell(0, shell.start());
    {
        let guard = session.lock_live();
        let live = guard.as_ref().unwrap();
        assert_eq!(live.layout_revision, revision);
        let (frame, _) = live.mux.terminal(0).unwrap().frame_for_attachment(1, false);
        assert_eq!((frame.cols, frame.rows), (60, 17));
    }
    command(&session, Command::ClosePane(1));
    session.attach(2, false, Access::Owner).unwrap();
    session.close().unwrap();
}

#[test]
fn closing_during_start_drops_the_late_child_and_preserves_the_remaining_tab() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    for close_session in [false, true] {
        let session = paused();
        session.attach(1, true, Access::Owner).unwrap();
        let (pane, shell) = take(&session).unwrap();
        let started = shell.start().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let pid = loop {
            let (frame, _) = started.0.frame_for_attachment(1, false);
            if let Some(pid) = frame_rows(&frame)
                .iter()
                .find_map(|line| line.strip_prefix("READY=")?.parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "PTY probe did not report its PID"
            );
            thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: The PID belongs to the test child. Only wait access is requested.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null());
        // SAFETY: OpenProcess returned a new, non-null owned handle.
        let child = unsafe { OwnedHandle::from_raw_handle(handle) };
        if close_session {
            session.close().unwrap();
        } else {
            command(&session, Command::ClosePane(pane));
        }
        session.complete_shell(pane, Ok(started));
        // SAFETY: child owns the process handle for the duration of the wait.
        let exit = unsafe { WaitForSingleObject(child.as_raw_handle(), 10000) };
        assert_eq!(exit, WAIT_OBJECT_0);
        if close_session {
            assert!(session.lock_live().is_none());
        } else {
            let guard = session.lock_live();
            let live = guard.as_ref().unwrap();
            assert!(live.mux.session(pane).is_none());
            assert_eq!(live.mux.pane_count(), 1);
            assert_eq!(live.last.pane, 1);
            assert!(!live.recovery.as_ref().unwrap().pending.contains_key(&pane));
        }
    }
}
