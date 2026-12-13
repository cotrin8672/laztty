use super::*;
use crate::session_server::{
    SessionKey, Wake,
    tests::{fixture, frame_rows},
};
use crate::session_wire::Command;
use laztty_session::Multiplexer;
use std::time::{Duration, Instant};

// Drive the worker at the boundary between reserving a slot and delivering
// its result, so close, detach and retry are independent of scheduler timing.
fn paused() -> Session {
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
        crate::session_server::resume::Policy::with_elevation(
            crate::session_pipe::Scope::Logon,
            false,
            false,
            || Ok(false),
        ),
        Some(layout),
        None,
        true,
    )
    .unwrap()
}

#[test]
fn close_while_the_choice_is_writing_never_restores_or_starts_that_pane() {
    use crate::session_server::persistence::{
        CwdSource, ExitState, OwnerKind, Relationship, VerificationSummary,
    };
    for result in [Ok(()), Err(anyhow::anyhow!("failed write"))] {
        let session = paused();
        session.attach(1, true).unwrap();
        let candidate = Arc::new(Resume {
            record_id: "a".repeat(32),
            argv: vec!["old.exe".into()],
            cwd: None,
            cwd_source: CwdSource::Default,
            owner_kind: OwnerKind::Root,
            reported_at: 1,
            exit_state: ExitState::Running,
            verification_summary: VerificationSummary {
                image: "C:/old.exe".into(),
                relationship: Relationship::Root,
            },
        });
        {
            let mut guard = session.lock_live();
            let live = guard.as_mut().unwrap();
            let recovery = live.recovery.as_mut().unwrap();
            recovery.pending.get_mut(&0).unwrap().1 = DormantState::ResumePending;
        }
        assert!(take(&session).is_none());
        command(&session, Command::ClosePane(0));
        let success = result.is_ok();
        assert_eq!(session.finish_choice(0, candidate, result).is_ok(), success);
        let mut guard = session.lock_live();
        let live = guard.as_mut().unwrap();
        assert!(live.candidates().is_empty());
        assert!(!live.recovery.as_ref().unwrap().pending.contains_key(&0));
        assert_eq!(live.next_shell().unwrap().0, 1);
    }
}

fn take(session: &Session) -> Option<(PaneId, PreparedShell)> {
    session.lock_live().as_mut()?.next_shell()
}

fn command(session: &Session, command: Command) {
    let revision = session.lock_live().as_ref().unwrap().layout_revision;
    session.command(1, Some(revision), None, command).unwrap();
}

#[test]
fn retry_requires_explicit_selection_and_never_duplicates_a_pending_launch() {
    let session = paused();
    assert!(take(&session).is_none());
    session.attach(1, true).unwrap();
    command(&session, Command::FocusPane(0));
    let (pane, _) = take(&session).unwrap();
    assert_eq!(pane, 0);
    command(&session, Command::FocusPane(0));
    assert!(take(&session).is_none());
    session.complete_shell(0, Err(anyhow::anyhow!("failed start")));
    assert!(take(&session).is_none());
    session.detach(1);
    session.attach(1, true).unwrap();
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
    session.attach(2, false).unwrap();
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
        session.attach(1, true).unwrap();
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
