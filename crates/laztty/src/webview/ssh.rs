//! One consented SSH attachment owns one Environment, including while there
//! are no visible pages. The UI thread keeps pumping exit events at shutdown.
mod profile;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::{Rc, Weak},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::Foundation::{E_ACCESSDENIED, E_POINTER},
    core::{HSTRING, Interface, PCWSTR},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, WM_QUIT,
};

use super::{ComApartment, Inbox, ProtocolPage, Step, messages::read_string};
use profile::Profile;

thread_local! {
    static RETIRING: RefCell<Vec<Rc<Attachment>>> = const { RefCell::new(Vec::new()) };
    static CLEANUPS: RefCell<Vec<JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
pub(crate) struct SshEnvironment(RefCell<Option<Rc<Attachment>>>);

impl SshEnvironment {
    pub(super) fn attachment(&self) -> Result<Rc<Attachment>> {
        if let Some(existing) = self.0.borrow().as_ref() {
            return Ok(existing.clone());
        }
        let attachment = Rc::new(Attachment {
            profile: RefCell::new(Some(Profile::create()?)),
            environment: RefCell::default(),
            waiting: RefCell::default(),
            token: Cell::default(),
            state: RefCell::default(),
            _com: ComApartment::new()?,
        });
        attachment.start()?;
        self.0.replace(Some(attachment.clone()));
        Ok(attachment)
    }
}

impl Drop for SshEnvironment {
    fn drop(&mut self) {
        if let Some(attachment) = self.0.take() {
            attachment.state.borrow_mut().disconnected = true;
            attachment.waiting.borrow_mut().clear();
            if !attachment.retire() {
                RETIRING.with_borrow_mut(|closing| closing.push(attachment));
            }
        }
    }
}

#[derive(Default)]
struct Lifetime {
    disconnected: bool,
    creating: usize,
    live: usize,
    browsers: BTreeSet<u32>,
    uncertain: bool,
}

impl Lifetime {
    fn stopped(&self) -> bool {
        self.disconnected
            && !self.uncertain
            && self.creating == 0
            && self.live == 0
            && self.browsers.is_empty()
    }
}

type Environment = windows::core::Result<ICoreWebView2Environment>;
pub(super) struct Attachment {
    profile: RefCell<Option<Profile>>,
    environment: RefCell<Option<Environment>>,
    waiting: RefCell<Vec<Weak<Inbox>>>,
    token: Cell<Option<i64>>,
    state: RefCell<Lifetime>,
    _com: ComApartment,
}

impl Attachment {
    fn start(self: &Rc<Self>) -> Result<()> {
        let profile = self.profile.borrow();
        let path = &profile
            .as_ref()
            .context("SSH WebView2 profile closed")?
            .path;
        let owner = Rc::downgrade(self);
        let completion = wv::CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |status, env| {
                if let Some(attachment) = owner.upgrade() {
                    let result = status
                        .and_then(|_| env.ok_or_else(|| E_POINTER.into()))
                        .and_then(|env| attachment.observe(env));
                    attachment.environment.replace(Some(result.clone()));
                    for waiter in attachment.waiting.take() {
                        if let Some(inbox) = waiter.upgrade() {
                            inbox.post(Step::Environment(result.clone()));
                        }
                    }
                    attachment.retire();
                }
                Ok(())
            },
        ));
        // SAFETY: the new profile, options and completion are live on this STA.
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(path.as_path()),
                &ProtocolPage::environment_options(true),
                &completion,
            )
        }
        .context("create isolated SSH WebView2 environment")
    }

    pub(super) fn subscribe(&self, inbox: &Rc<Inbox>) {
        if let Some(environment) = self.environment.borrow().as_ref() {
            inbox.post(Step::Environment(environment.clone()));
        } else {
            let mut waiting = self.waiting.borrow_mut();
            waiting.retain(|w| w.strong_count() != 0);
            waiting.push(Rc::downgrade(inbox));
        }
    }

    fn observe(self: &Rc<Self>, environment: ICoreWebView2Environment) -> Environment {
        let env: ICoreWebView2Environment7 = environment.cast()?;
        // SAFETY: this STA owns the environment. read_string frees the COM result.
        let actual = read_string(|out| unsafe { env.UserDataFolder(out) })?;
        if !self
            .profile
            .borrow()
            .as_ref()
            .is_some_and(|p| p.matches(&actual))
        {
            tracing::error!(
                "WebView2 ignored the requested SSH user data directory. Refusing page."
            );
            return Err(E_ACCESSDENIED.into());
        }
        let owner = Rc::downgrade(self);
        let handler = wv::BrowserProcessExitedEventHandler::create(Box::new(move |_, args| {
            if let Some(attachment) = owner.upgrade() {
                let mut pid = 0;
                // SAFETY: event arguments and PID storage are live for this call.
                unsafe { args.ok_or(E_POINTER)?.BrowserProcessId(&mut pid)? };
                attachment.state.borrow_mut().browsers.remove(&pid);
                attachment.retire();
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: the STA retains this environment until retirement.
        unsafe { env.add_BrowserProcessExited(&handler, &mut token)? };
        self.token.set(Some(token));
        Ok(environment)
    }

    pub(super) fn creating(self: &Rc<Self>) -> Creating {
        self.state.borrow_mut().creating += 1;
        Creating(self.clone())
    }

    pub(super) fn controller(
        self: &Rc<Self>,
        controller: &ICoreWebView2Controller,
    ) -> windows::core::Result<ControllerLease> {
        let mut pid = 0;
        // SAFETY: this is a newly created controller, before navigation.
        let result = unsafe {
            controller
                .CoreWebView2()
                .and_then(|view| view.BrowserProcessId(&mut pid))
        };
        let mut state = self.state.borrow_mut();
        if result.is_err() || pid == 0 {
            state.uncertain = true;
            return Err(E_ACCESSDENIED.into());
        }
        if state.browsers.insert(pid) {
            let profile = self.profile.borrow();
            if let Some(profile) = profile.as_ref()
                && let Err(error) = profile.record(pid)
            {
                tracing::warn!("record SSH WebView2 process: {error}");
                return Err(E_ACCESSDENIED.into());
            }
        }
        if state.disconnected {
            return Err(E_ACCESSDENIED.into());
        }
        // SAFETY: no page has been loaded. This controller is on this STA.
        unsafe {
            controller
                .cast::<ICoreWebView2Controller4>()?
                .SetAllowExternalDrop(false)?;
        }
        state.live += 1;
        Ok(ControllerLease(self.clone()))
    }

    fn retire(&self) -> bool {
        if self.environment.borrow().is_none() || !self.state.borrow().stopped() {
            return false;
        }
        // A controller can fail during creation, before it gives us a PID.
        // Check the whole process collection as well as matching exit events.
        if self.profile.borrow().is_none() {
            return true;
        }
        if let Some(Ok(env)) = self.environment.borrow().as_ref()
            && !processes_stopped(env).unwrap_or(false)
        {
            return false;
        }
        if let Some(profile) = self.profile.take() {
            if let Some(token) = self.token.take()
                && let Some(Ok(env)) = self.environment.borrow().as_ref()
                && let Ok(env) = env.cast::<ICoreWebView2Environment5>()
            {
                // SAFETY: subscription and environment belong to this STA.
                let _ = unsafe { env.remove_BrowserProcessExited(token) };
            }
            CLEANUPS.with_borrow_mut(|jobs| {
                jobs.retain(|job| !job.is_finished());
                match std::thread::Builder::new()
                    .name("ssh-webview-cleanup".into())
                    .spawn(move || profile.cleanup())
                {
                    Ok(job) => jobs.push(job),
                    Err(e) => tracing::warn!("defer SSH WebView2 cleanup: {e}"),
                }
            });
        }
        true
    }
}

fn processes_stopped(env: &ICoreWebView2Environment) -> windows::core::Result<bool> {
    let mut count = 0;
    // SAFETY: this STA owns the environment and the returned collection.
    unsafe {
        env.cast::<ICoreWebView2Environment8>()?
            .GetProcessInfos()?
            .Count(&mut count)?;
    }
    Ok(count == 0)
}

pub(super) struct Creating(Rc<Attachment>);
impl Drop for Creating {
    fn drop(&mut self) {
        self.0.state.borrow_mut().creating -= 1;
        self.0.retire();
    }
}

pub(super) struct ControllerLease(Rc<Attachment>);
impl Drop for ControllerLease {
    fn drop(&mut self) {
        self.0.state.borrow_mut().live -= 1;
        self.0.retire();
    }
}

pub(crate) fn finish_ssh_shutdown() {
    let closing = RETIRING.take();
    let start = Instant::now();
    while closing.iter().any(|a| !a.retire()) {
        if start.elapsed() > Duration::from_secs(8) {
            tracing::warn!("SSH WebView2 shutdown incomplete; keeping unconfirmed profiles");
            break;
        }
        let mut msg = MSG::default();
        // SAFETY: winit has returned, the application is gone and this STA
        // still owns all pending WebView2 callbacks. No GUI state is borrowed.
        unsafe {
            if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message != WM_QUIT {
                    DispatchMessageW(&msg);
                }
            } else {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    50,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
    }
    for job in CLEANUPS.take() {
        let _ = job.join();
    }
}

pub(super) fn restrict(view: &ICoreWebView2) -> windows::core::Result<()> {
    let external = wv::LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
        // SAFETY: this callback receives the live event args on the STA.
        unsafe { args.ok_or(E_POINTER)?.SetCancel(true) }
    }));
    let download = wv::DownloadStartingEventHandler::create(Box::new(|_, args| {
        // SAFETY: this callback receives the live event args on the STA.
        unsafe { args.ok_or(E_POINTER)?.SetCancel(true) }
    }));
    let mut token = 0;
    // SAFETY: configure all restrictions before the first document or preload.
    // Unsupported Runtime versions fail closed for this page.
    unsafe {
        view.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(&external, &mut token)?;
        view.cast::<ICoreWebView2_4>()?
            .add_DownloadStarting(&download, &mut token)?;
        let settings: ICoreWebView2Settings4 = view.Settings()?.cast()?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_requires_disconnect_no_live_or_pending_controllers_and_all_exit_events() {
        let mut state = Lifetime {
            live: 2,
            browsers: BTreeSet::from([7]),
            ..Default::default()
        };
        state.live -= 1;
        assert!(!state.stopped());
        state.live -= 1;
        state.browsers.remove(&7);
        assert!(!state.stopped());
        state.creating += 1;
        state.disconnected = true;
        assert!(!state.stopped());
        state.browsers.insert(9);
        state.creating -= 1;
        state.browsers.remove(&7);
        assert!(!state.stopped());
        state.browsers.remove(&9);
        assert!(state.stopped());
        state.uncertain = true;
        assert!(!state.stopped());
    }
}
