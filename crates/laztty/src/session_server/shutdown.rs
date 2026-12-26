//! The server outlives attached windows. A hidden top-level window receives
//! the end-session broadcasts even when no GUI is attached.
use super::{Server, Session, Slot, lock_or_recover};
use anyhow::{Context, Result, bail, ensure};
use std::{
    cell::{Cell, OnceCell},
    io,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, OnceLock, Weak, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ENDSESSION_CLOSEAPP,
            GetMessageW, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
            RegisterWindowMessageW, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
        },
    },
    w,
};

const CLASS: *const u16 = w!("LazttySessionShutdown");
const SAVE_BUDGET: Duration = Duration::from_secs(4);

type Pending = Arc<Mutex<Option<mpsc::SyncSender<Result<()>>>>>;

struct WindowState {
    owner: Weak<Server>,
    pending: Pending,
    explicit: Cell<ExplicitSave>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExplicitSave {
    Idle,
    Frozen,
    Complete,
}

impl WindowState {
    fn notify_os(&self, message: u32, wparam: WPARAM) {
        match self.explicit.get() {
            ExplicitSave::Complete => return,
            // A cancellation only undoes the OS query, not a failed
            // explicit seal. Its writers may already have committed.
            ExplicitSave::Frozen if message == WM_ENDSESSION && wparam == 0 => return,
            _ => {}
        }
        if let Some(server) = self.owner.upgrade() {
            notify(&server, message, wparam);
        }
    }
}

thread_local! {
    // Exactly one window on this thread. Do not keep the server alive.
    static OWNER: OnceCell<WindowState> = const { OnceCell::new() };
}

static SAVE_AND_EXIT: OnceLock<u32> = OnceLock::new();

pub(super) struct Controller {
    window: usize,
    pending: Pending,
}

impl Controller {
    pub(super) fn save_and_exit(&self) -> Result<()> {
        let (send, reply) = mpsc::sync_channel(1);
        let mut pending = lock_or_recover(&self.pending);
        ensure!(pending.is_none(), "workspace save is already in progress");
        *pending = Some(send);
        let message = *SAVE_AND_EXIT.get().context("missing save message")?;
        // SAFETY: This is the hidden window created by start. The message
        // carries no data; the in-process mailbox is the trusted request.
        if unsafe { PostMessageW(self.window as HWND, message, 0, 0) } == 0 {
            pending.take();
            return Err(io::Error::last_os_error()).context("wake the shutdown listener");
        }
        drop(pending);
        reply
            .recv()
            .context("shutdown listener stopped before saving")?
    }
}

pub(super) fn listen(server: &Arc<Server>) -> Result<Controller> {
    start(server).map(|(controller, _)| controller)
}

fn start(server: &Arc<Server>) -> Result<(Controller, thread::JoinHandle<()>)> {
    // SAFETY: Windows reads a NUL-terminated static string and returns an ID.
    let message = unsafe { RegisterWindowMessageW(w!("laztty.session.save-and-exit")) };
    if message == 0 {
        return Err(io::Error::last_os_error()).context("register save message");
    }
    let _ = SAVE_AND_EXIT.set(message);
    let pending = Pending::default();
    let state = WindowState {
        owner: Arc::downgrade(server),
        pending: pending.clone(),
        explicit: Cell::new(ExplicitSave::Idle),
    };
    let (send, ready) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("session shutdown".into())
        .spawn(move || {
            let _ = OWNER.with(|cell| cell.set(state));
            let window = match create_window() {
                Ok(window) => window,
                Err(error) => {
                    let _ = send.send(Err(error));
                    return;
                }
            };
            // SAFETY: This thread owns the window and its MSG buffer until exit.
            unsafe {
                if send.send(Ok(window as usize)).is_ok() {
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                        DispatchMessageW(&message);
                    }
                }
                DestroyWindow(window);
            }
            OWNER.with(|cell| {
                if let Some(state) = cell.get() {
                    lock_or_recover(&state.pending).take();
                }
            });
        })?;
    let window = ready
        .recv()
        .context("shutdown listener failed to start")??;
    Ok((Controller { window, pending }, worker))
}

fn create_window() -> Result<HWND> {
    static REGISTERED: OnceLock<io::Result<()>> = OnceLock::new();
    // SAFETY: A null name selects the executable, which remains loaded.
    let module = unsafe { GetModuleHandleW(null()) };
    if module.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    if let Err(error) = REGISTERED.get_or_init(|| {
        let class = WNDCLASSW {
            hInstance: module,
            lpszClassName: CLASS,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        // SAFETY: Class name and procedure are static, class is valid for the call.
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }) {
        bail!("register shutdown listener: {error}");
    }
    // SAFETY: The registered class is local to this module. No parent and
    // no WS_VISIBLE make this a hidden top-level window, not HWND_MESSAGE.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS,
            null(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error()).context("create shutdown listener");
    }
    Ok(hwnd)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        _ if SAVE_AND_EXIT.get().copied() == Some(message) => {
            OWNER.with(|cell| {
                let Some(state) = cell.get() else { return };
                let Some(reply) = lock_or_recover(&state.pending).take() else {
                    return;
                };
                let result = state
                    .owner
                    .upgrade()
                    .context("session server exited")
                    .and_then(|server| save_for_exit(&server, &state.explicit));
                let _ = reply.send(result);
            });
            0
        }
        WM_QUERYENDSESSION | WM_ENDSESSION => {
            // Restart Manager can leave a process alive after CLOSEAPP.
            // Never seal a running workspace for an application-only update.
            if lparam.cast_unsigned() as u32 & ENDSESSION_CLOSEAPP != 0 {
                return isize::from(message == WM_QUERYENDSESSION);
            }
            OWNER.with(|cell| {
                if let Some(state) = cell.get() {
                    state.notify_os(message, wparam);
                }
            });
            isize::from(message == WM_QUERYENDSESSION)
        }
        // Closing an invisible window must not silently disable future saves.
        WM_CLOSE => {
            if OWNER
                .with(|cell| cell.get().and_then(|state| state.owner.upgrade()))
                .is_none()
            {
                // SAFETY: This is the listener's own thread.
                unsafe { PostQuitMessage(0) };
            }
            0
        }
        // SAFETY: Forward the original window message unmodified.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn notify(server: &Server, message: u32, wparam: WPARAM) {
    let deadline = Instant::now() + SAVE_BUDGET;
    let cancel = message == WM_ENDSESSION && wparam == 0;
    let sessions = server.snapshot_gate(cancel);
    if cancel {
        for session in sessions {
            session.thaw();
        }
        return;
    }
    for session in &sessions {
        session.freeze();
    }
    if message == WM_ENDSESSION {
        save_all(&sessions, deadline, false);
    }
}

fn save_for_exit(server: &Server, explicit: &Cell<ExplicitSave>) -> Result<()> {
    let deadline = Instant::now() + SAVE_BUDGET;
    let was_frozen = server.frozen.swap(true, Ordering::AcqRel);
    let result = (|| {
        // A session already admitted before the freeze must have published
        // (or failed) before we can claim to have saved every workspace.
        let sessions = loop {
            let finished = lock_or_recover(&server.sessions)
                .values()
                .all(|slot| matches!(slot, Slot::Running(_)));
            if finished {
                break server.snapshot_gate(false);
            }
            ensure!(Instant::now() < deadline, "a workspace is still starting");
            thread::sleep(Duration::from_millis(2));
        };
        ensure!(
            server.store.is_some() || sessions.is_empty(),
            "a running workspace has no storage"
        );
        // A timed-out write can still finish; thawing before its result
        // is known could let a user modify an already sealed workspace.
        explicit.set(ExplicitSave::Frozen);
        for session in &sessions {
            session.freeze();
        }
        ensure!(
            save_all(&sessions, deadline, true),
            "not all workspaces could be saved"
        );
        for session in sessions {
            session.release_saved();
        }
        explicit.set(ExplicitSave::Complete);
        Ok(())
    })();
    if result.is_err() && explicit.get() == ExplicitSave::Idle && !was_frozen {
        for session in server.snapshot_gate(true) {
            session.thaw();
        }
    }
    result
}

fn save_all(sessions: &[Arc<Session>], deadline: Instant, may_retry: bool) -> bool {
    // A busy session cannot spend the other workspaces' entire save budget.
    let (done, pending) = mpsc::channel();
    let mut saved = true;
    let mut remaining = sessions.len();
    for session in sessions {
        let session = Arc::clone(session);
        let done = done.clone();
        if let Err(error) = thread::Builder::new()
            .name("workspace shutdown".into())
            .spawn(move || {
                let result = if may_retry {
                    session.seal(deadline, true)
                } else {
                    session.shutdown(deadline)
                };
                if let Err(error) = &result {
                    tracing::warn!("workspace shutdown: {error:#}");
                }
                let _ = done.send(result.is_ok());
            })
        {
            tracing::warn!("cannot start workspace shutdown: {error}");
            saved = false;
        }
    }
    drop(done);
    loop {
        match pending.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(sealed) => {
                saved &= sealed;
                remaining -= 1;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return saved && remaining == 0,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!("workspace shutdown deadline expired");
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session_server::tests::{Harness, fixture},
        session_wire::Control,
    };
    use laztty_session::Multiplexer;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetParent, IsWindowVisible, SendMessageW};

    #[test]
    fn save_and_exit_seals_all_workspaces_and_only_consumes_a_trusted_request() {
        use crate::{
            persistence::{
                CwdSource, ExitState, OwnerKind, Relationship, Resume, Store, VerificationSummary,
                model::ShutdownState,
            },
            session_wire::ControlReply,
        };
        use laztty_session::Direction;
        let root = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
        let mut shapes = Vec::new();
        let mut candidate_pane = None;
        let candidate = Arc::new(Resume {
            record_id: "a".repeat(32),
            confirm: true,
            argv: vec!["fixture.exe".into()],
            cwd: None,
            cwd_source: CwdSource::Default,
            owner_kind: OwnerKind::Job,
            reported_at: 1,
            exit_state: ExitState::ExitPending,
            verification_summary: VerificationSummary {
                image: "C:/fixture.exe".into(),
                relationship: Relationship::DirectShellChild,
            },
        });
        for name in ["first", "second"] {
            let mut launch = fixture();
            launch.program_resume = true;
            let mut attachment = Some(h.server.create(name.into(), launch, None).unwrap());
            h.wait(&mut attachment, crate::session_server::tests::ready_pid);
            let pane = h.snapshot(&mut attachment).active;
            let session = &attachment.as_ref().unwrap().session;
            let cwd = Some(root.path().to_string_lossy().into_owned());
            assert!(matches!(
                session
                    .control(Control::Split {
                        select: false,
                        pane_id: pane,
                        direction: Direction::Right,
                        cwd: cwd.clone(),
                        argv: Vec::new()
                    })
                    .unwrap(),
                ControlReply::Created { .. }
            ));
            assert!(matches!(
                session
                    .control(Control::NewTab {
                        source_pane: None,
                        select: false,
                        ssh_host: None,
                        cwd,
                        argv: Vec::new()
                    })
                    .unwrap(),
                ControlReply::Created { .. }
            ));
            let shape = session.control(Control::Panes {}).unwrap();
            let ControlReply::Panes { panes } = shape else {
                panic!("expected all saved panes")
            };
            assert_eq!(panes.len(), 3);
            shapes.push((
                name,
                panes
                    .into_iter()
                    .map(|pane| (pane.pane_id, pane.tab_id, pane.rect, pane.cwd))
                    .collect::<Vec<_>>(),
            ));
            if name == "first" {
                session.seed_exit_candidate(pane, candidate.clone());
                candidate_pane = Some(pane);
            }
        }
        let server = Arc::new(h.server);
        let store = server.store.as_ref().unwrap();
        let (controller, thread) = start(&server).unwrap();
        let window = controller.window as HWND;
        let message = *SAVE_AND_EXIT.get().unwrap();
        // A public window message lacks the in-process ticket and must not seal anything.
        // SAFETY: The handle is our live test window; no pointers are sent.
        unsafe { SendMessageW(window, message, 0, 0) };
        assert!(!server.frozen.load(Ordering::Acquire));
        for (name, _) in &shapes {
            assert_eq!(store.saved(name).shutdown_state, ShutdownState::Running);
        }
        let second = server.get("second").unwrap();
        thread::scope(|tests| {
            let (held, locked) = mpsc::sync_channel(1);
            let (release, wait) = mpsc::sync_channel(1);
            let second = &second;
            tests.spawn(move || {
                second.lock_live_for_exit_test(|| {
                    held.send(()).unwrap();
                    wait.recv().unwrap();
                })
            });
            locked.recv().unwrap();
            let save = tests.spawn(|| controller.save_and_exit());
            let deadline = Instant::now() + Duration::from_secs(2);
            while !server.frozen.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            // The second live lock is still held, so the first request cannot
            // finish yet. Queue repeated, unsourced notifications during save.
            for _ in 0..3 {
                // SAFETY: A pointer-free asynchronous message to our own test window.
                assert_ne!(unsafe { PostMessageW(window, message, 0, 0) }, 0);
            }
            release.send(()).unwrap();
            save.join().unwrap().unwrap();
        });
        for (name, _) in &shapes {
            let saved = store.saved(name);
            assert_eq!(saved.shutdown_state, ShutdownState::Clean);
            let layout = saved.layout.unwrap();
            assert_eq!(layout.tabs.len(), 2);
            assert_eq!(layout.panes.len(), 3);
            if *name == "first" {
                let pane = layout
                    .panes
                    .iter()
                    .find(|p| Some(p.id) == candidate_pane)
                    .unwrap();
                assert_eq!(pane.data.resume.as_ref(), Some(candidate.as_ref()));
            }
            let raw = store.index_path(name).with_file_name("owner.json");
            let mut owner: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&raw).unwrap()).unwrap();
            // The native CLI fixture waits for a real process exit. This unit
            // fixture outlives its Server, so model the prior process's departure.
            owner["created"] = serde_json::json!(1);
            std::fs::write(raw, serde_json::to_vec(&owner).unwrap()).unwrap();
        }
        // A repeated synchronous wake still cannot save without a new ticket.
        // SAFETY: This message is pointer-free and addressed to this test window.
        unsafe { SendMessageW(window, message, 0, 0) };
        assert!(
            server
                .get("first")
                .unwrap()
                .control(Control::Panes {})
                .is_err()
        );
        drop(second);
        drop(server);
        // SAFETY: The weak owner is gone, so this only stops the test message pump.
        unsafe { SendMessageW(window, WM_CLOSE, 0, 0) };
        thread.join().unwrap();

        let mut restarted = Harness::new();
        restarted.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
        let entries = restarted
            .server
            .store
            .as_ref()
            .unwrap()
            .list_saved()
            .unwrap();
        assert_eq!(entries.len(), 2);
        for entry in entries {
            let (name, expected) = shapes
                .iter()
                .find(|(name, _)| *name == entry.target.name)
                .unwrap();
            assert_eq!(entry.reason, "clean shutdown");
            let mut launch = fixture();
            launch.argv.clear();
            launch.program_resume = true;
            let mut attachment = None;
            restarted
                .server
                .recovery_request(
                    &mut attachment,
                    crate::session_wire::Request::Recover {
                        target: entry.target,
                        launch,
                    },
                )
                .unwrap();
            let reply = attachment
                .as_ref()
                .unwrap()
                .session
                .control(Control::Panes {})
                .unwrap();
            let ControlReply::Panes { panes } = reply else {
                panic!("expected restored panes")
            };
            let shape = panes
                .into_iter()
                .map(|pane| (pane.pane_id, pane.tab_id, pane.rect, pane.cwd))
                .collect::<Vec<_>>();
            assert_eq!(&shape, expected, "{name}");
            if *name == "first" {
                let pane = candidate_pane.unwrap();
                restarted.command(
                    &mut attachment,
                    None,
                    crate::session_wire::Command::FocusPane(pane),
                );
                let view = restarted.snapshot(&mut attachment);
                assert!(view.dormant.iter().any(|entry| entry.id == pane
                    && entry.state == crate::session_wire::DormantState::ResumePending));
            }
        }
    }

    #[test]
    fn a_live_workspace_without_storage_keeps_running_and_is_not_sealed() {
        let h = Harness::new();
        let session = h.server.create("volatile".into(), fixture(), None).unwrap();
        let server = Arc::new(h.server);
        let (controller, thread) = start(&server).unwrap();
        let window = controller.window as HWND;
        assert_eq!(
            controller.save_and_exit().unwrap_err().to_string(),
            "a running workspace has no storage"
        );
        assert!(!server.frozen.load(Ordering::Acquire));
        assert!(session.session.control(Control::Panes {}).is_ok());
        drop(session);
        drop(server);
        // SAFETY: This is the test's own listener with no active owner.
        unsafe { SendMessageW(window, WM_CLOSE, 0, 0) };
        thread.join().unwrap();
    }

    #[test]
    fn a_failed_explicit_save_can_be_retried_or_sealed_by_real_end_session() {
        use crate::{
            persistence::{Store, model::ShutdownState},
            session_pipe::issue_save_and_exit_for_test,
        };
        use std::{fs::File, os::windows::fs::OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        for before_logoff in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut h = Harness::new();
            h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
            let mut attachment = Some(h.server.create("retry".into(), fixture(), None).unwrap());
            h.wait(&mut attachment, crate::session_server::tests::ready_pid);
            let session = &attachment.as_ref().unwrap().session;
            let server = Arc::new(h.server);
            let store = server.store.as_ref().unwrap();
            let before = store.saved("retry");
            let blocker = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(store.index_path("retry"))
                .unwrap();
            let (controller, worker) = start(&server).unwrap();
            let hwnd = controller.window as HWND;
            // The real fixed-format pipe returns failure before the controller
            // will permit exit. The disk and the live session are still present.
            assert!(!issue_save_and_exit_for_test(|| controller.save_and_exit()));
            assert_eq!(store.saved("retry"), before);
            session.lock_live_for_exit_test(|| ());
            assert!(server.frozen.load(Ordering::Acquire));
            drop(blocker);

            // SAFETY: All messages are synchronous and contain no pointers.
            // They only target the listener created for this disposable fixture.
            unsafe {
                let update = ENDSESSION_CLOSEAPP as isize;
                SendMessageW(hwnd, WM_QUERYENDSESSION, 0, update);
                SendMessageW(hwnd, WM_ENDSESSION, 1, update);
                SendMessageW(hwnd, WM_QUERYENDSESSION, 0, 0);
                SendMessageW(hwnd, WM_ENDSESSION, 0, 0);
                // A registered message without a ticket must not retry.
                SendMessageW(hwnd, *SAVE_AND_EXIT.get().unwrap(), 0, 0);
            }
            assert!(server.frozen.load(Ordering::Acquire));
            assert_eq!(store.saved("retry"), before);
            if before_logoff {
                // SAFETY: Simulate Windows' actual final notification on the
                // isolated test listener, never on the interactive desktop.
                unsafe { SendMessageW(hwnd, WM_ENDSESSION, 1, 0) };
            } else {
                assert!(issue_save_and_exit_for_test(|| controller.save_and_exit()));
            }
            let saved = store.saved("retry");
            assert_eq!(saved.shutdown_state, ShutdownState::Clean);
            assert_eq!(saved.saved_generation, before.saved_generation + 1);
            assert_eq!(saved.layout, before.layout);

            drop(attachment);
            drop(server);
            // SAFETY: The weak owner is gone; this stops only our listener.
            unsafe { SendMessageW(hwnd, WM_CLOSE, 0, 0) };
            worker.join().unwrap();
        }
    }

    #[test]
    fn query_while_creating_keeps_the_published_session_available_on_cancel() {
        let root = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.server.store = Some(crate::persistence::Store::isolated(root.path().join("v1")).unwrap());
        let server = &h.server;
        let store = server.store.as_ref().unwrap();
        let attachment = server
            .open_session(
                "starting".into(),
                fixture(),
                |name| {
                    let writer = store.create(name)?;
                    notify(server, WM_QUERYENDSESSION, 0);
                    Ok((None, Some(writer)))
                },
                false,
            )
            .unwrap();
        let session = server.get("starting").unwrap();
        assert!(session.control(Control::Panes {}).is_err());
        notify(server, WM_ENDSESSION, 0);
        assert!(session.control(Control::Panes {}).is_ok());
        assert!(Arc::ptr_eq(&attachment.session, &session));
        notify(server, WM_QUERYENDSESSION, 0);
        notify(server, WM_ENDSESSION, 1);
        assert!(session.control(Control::Panes {}).is_err());
        assert!(session.shutdown(Instant::now()).is_ok());
        assert!(store.saved("starting").layout.is_some());
    }

    #[test]
    fn query_cancelled_before_publication_does_not_freeze_the_new_session() {
        let h = Harness::new();
        let server = &h.server;
        let attached = server
            .open_session(
                "late".into(),
                fixture(),
                |_| {
                    notify(server, WM_QUERYENDSESSION, 0);
                    assert!(server.reserve("blocked".into()).is_err());
                    notify(server, WM_ENDSESSION, 0);
                    Ok((None, None))
                },
                false,
            )
            .unwrap();
        let session = server.get("late").unwrap();
        assert!(Arc::ptr_eq(&session, &attached.session));
        assert!(session.control(Control::Panes {}).is_ok());
    }

    #[test]
    fn hidden_window_freezes_detached_sessions_and_releases_them_on_cancel() {
        let server = Arc::new(Harness::new().server);
        let mux = Multiplexer::new((), (80, 24), std::env::current_dir().unwrap(), "nu".into());
        let layout = mux
            .snapshot((mux.tab_at(0).unwrap(), 0), |_, _| ())
            .validate()
            .unwrap();
        drop(
            server
                .create("work".into(), fixture(), Some(layout))
                .unwrap(),
        );
        let session = server.get("work").unwrap();
        let _starting = server.reserve("starting".into()).unwrap();
        let (controller, worker) = start(&server).unwrap();
        let hwnd = controller.window as HWND;
        // SAFETY: This handle belongs to the test listener. Send only
        // synchronous, pointer-free messages to this specific window.
        unsafe {
            assert_eq!(IsWindowVisible(hwnd), 0);
            assert!(GetParent(hwnd).is_null());
            let update = ENDSESSION_CLOSEAPP as isize;
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, 0, update), 1);
            assert_eq!(SendMessageW(hwnd, WM_ENDSESSION, 1, update), 0);
            assert!(session.control(Control::Panes {}).is_ok());
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, 0, 0), 1);
            assert!(server.reserve("blocked".into()).is_err());
            assert!(session.control(Control::Panes {}).is_err());
            assert_eq!(SendMessageW(hwnd, WM_ENDSESSION, 0, 0), 0);
            assert!(session.control(Control::Panes {}).is_ok());
            assert!(server.reserve("blocked".into()).is_ok());
            // Windows can deliver a final notification without a query.
            assert_eq!(SendMessageW(hwnd, WM_ENDSESSION, 1, 0), 0);
            assert!(session.control(Control::Panes {}).is_err());
            assert!(server.frozen.load(Ordering::Acquire));
            drop(server);
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        worker.join().unwrap();
    }
}
