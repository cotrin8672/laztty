//! The server outlives attached windows. A hidden top-level window receives
//! the end-session broadcasts even when no GUI is attached.
use super::{Server, Session};
use anyhow::{Context, Result, bail};
use std::{
    cell::OnceCell,
    io,
    ptr::{null, null_mut},
    sync::{Arc, OnceLock, Weak, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ENDSESSION_CLOSEAPP,
            GetMessageW, MSG, PostQuitMessage, RegisterClassW, WM_CLOSE, WM_ENDSESSION,
            WM_QUERYENDSESSION, WNDCLASSW,
        },
    },
    w,
};

const CLASS: *const u16 = w!("LazttySessionShutdown");
const SAVE_BUDGET: Duration = Duration::from_secs(4);

thread_local! {
    // Exactly one window on this thread. Do not keep the server alive.
    static OWNER: OnceCell<Weak<Server>> = const { OnceCell::new() };
}

pub(super) fn listen(server: &Arc<Server>) -> Result<()> {
    start(server).map(|_| ())
}

fn start(server: &Arc<Server>) -> Result<(usize, thread::JoinHandle<()>)> {
    let owner = Arc::downgrade(server);
    let (send, ready) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("session shutdown".into())
        .spawn(move || {
            let _ = OWNER.with(|cell| cell.set(owner));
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
        })?;
    let hwnd = ready
        .recv()
        .context("shutdown listener failed to start")??;
    Ok((hwnd, worker))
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
        WM_QUERYENDSESSION | WM_ENDSESSION => {
            // Restart Manager can leave a process alive after CLOSEAPP.
            // Never seal a running workspace for an application-only update.
            if lparam.cast_unsigned() as u32 & ENDSESSION_CLOSEAPP != 0 {
                return isize::from(message == WM_QUERYENDSESSION);
            }
            if let Some(server) = OWNER.with(|owner| owner.get().and_then(Weak::upgrade)) {
                notify(&server, message, wparam);
            }
            isize::from(message == WM_QUERYENDSESSION)
        }
        // Closing an invisible window must not silently disable future saves.
        WM_CLOSE => {
            if OWNER
                .with(|owner| owner.get().and_then(Weak::upgrade))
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
        save_all(sessions, deadline);
    }
}

fn save_all(sessions: Vec<Arc<Session>>, deadline: Instant) {
    // A busy session cannot spend the other workspaces' entire save budget.
    let (done, pending) = mpsc::channel();
    for session in sessions {
        let done = done.clone();
        if let Err(error) = thread::Builder::new()
            .name("workspace shutdown".into())
            .spawn(move || {
                if let Err(error) = session.shutdown(deadline) {
                    tracing::warn!("workspace shutdown: {error:#}");
                }
                let _ = done.send(());
            })
        {
            tracing::warn!("cannot start workspace shutdown: {error}");
        }
    }
    drop(done);
    loop {
        match pending.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!("workspace shutdown deadline expired");
                break;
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
        let (handle, worker) = start(&server).unwrap();
        let hwnd = handle as HWND;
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
