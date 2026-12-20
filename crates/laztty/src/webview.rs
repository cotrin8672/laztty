mod handlers;
mod inbox;
mod messages;
mod page;
mod protocol;
mod ssh;
mod viewport;

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use laztty_render::CompositionOverlay;
use laztty_surface::{ForwardChord, Navigation, PageOutcome};
use serde_json::Value;
use url::Url;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND},
        System::Com::CoCreateGuid,
    },
    core::{HSTRING, Interface, PCWSTR},
};

use crate::config::{Action, PrintableShortcut};
use crate::gui::ComApartment;
use handlers::{
    configure_focus, configure_local_page, configure_page_settings, read_navigation_status,
};
#[cfg(test)]
use inbox::InputFocus;
use inbox::{Controller, Inbox, Live, Step};
use page::allows_local_page;
use protocol::{KeyboardFrames, ProtocolPage};

use crate::session_wire::NativePageEvent;
pub(crate) use inbox::ShortcutResolver;
pub(crate) use page::{FocusEvent, Page, Placement};
pub(crate) use ssh::{SshEnvironment, finish_ssh_shutdown};

enum Source {
    Local(Page),
    Protocol(Rc<ProtocolPage>),
}

pub(crate) struct WebView {
    // Weak callback references stop waking the host once the inbox drops.
    inbox: Rc<Inbox>,
    live: Option<Live>,
    _environment: Option<ICoreWebView2Environment>,
    overlay: CompositionOverlay,
    hwnd: HWND,
    source: Source,
    entry_url: Url,
    placement: Option<Placement>,
    ready: bool,
    // COM objects and the visual are released before uninitializing the STA.
    ssh: Option<Rc<ssh::Attachment>>,
    _offline_environment: Option<SshEnvironment>,
    _apartment: ComApartment,
}

impl Drop for WebView {
    fn drop(&mut self) {
        if let Some(page) = self.protocol() {
            page.cancel_resources();
        }
    }
}

impl WebView {
    pub(crate) fn start(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        page: Page,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_source(hwnd, overlay, Source::Local(page), wake, None)
    }

    pub(crate) fn start_session(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        surface: &crate::session_wire::Surface,
        remote: bool,
        ssh: Option<&SshEnvironment>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let page = Rc::new(ProtocolPage::new(surface, remote)?);
        Self::start_source(hwnd, overlay, Source::Protocol(page), wake, ssh)
    }

    pub(crate) fn set_layer(&self, layer: laztty_render::WebViewLayer) -> Result<()> {
        Ok(self.overlay.set_layer(layer)?)
    }

    pub(crate) fn place_above(&self, sibling: &Self) -> Result<()> {
        Ok(self.overlay.place_above(&sibling.overlay)?)
    }

    fn start_source(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        source: Source,
        wake: impl Fn() + Send + Sync + 'static,
        ssh: Option<&SshEnvironment>,
    ) -> Result<Self> {
        let apartment = ComApartment::new().context("initialize WebView2 COM apartment")?;
        let (profile_name, entry_url, environment_options) = match &source {
            Source::Local(page) => {
                // Virtual host mappings can be shared by WebViews in one browser process.
                let host = format!(
                    "page-{:032x}.laztty.invalid",
                    // SAFETY: `CoCreateGuid` has no pointer preconditions.
                    unsafe { CoCreateGuid()? }.to_u128()
                );
                ("webview", page.url(&host)?, None)
            }
            Source::Protocol(page) => {
                // Environments sharing a browser process must register identical schemes.
                (
                    "webview-orzma",
                    page.entry().clone(),
                    Some(ProtocolPage::environment_options(false)),
                )
            }
        };
        let offline = matches!(&source, Source::Protocol(page) if page.offline());
        let offline_environment = offline.then(SshEnvironment::default);
        let selected_environment = offline_environment.as_ref().or(ssh);
        let webview = Self {
            inbox: Rc::new(Inbox {
                next: Cell::new(None),
                focus_events: RefCell::new(Vec::new()),
                shortcuts: RefCell::default(),
                shortcut_actions: RefCell::default(),
                shortcut_nonce: format!(
                    "{:032x}",
                    // SAFETY: `CoCreateGuid` has no pointer preconditions.
                    unsafe { CoCreateGuid()? }.to_u128()
                ),
                keyboard_frames: KeyboardFrames::default(),
                input_focus: Cell::default(),
                shortcut_leader_until: Cell::default(),
                modal_shortcuts: RefCell::default(),
                wake: Arc::new(wake),
            }),
            live: None,
            _environment: None,
            overlay,
            hwnd: HWND(hwnd),
            source,
            entry_url,
            placement: None,
            ready: false,
            ssh: selected_environment
                .map(SshEnvironment::attachment)
                .transpose()?,
            _offline_environment: offline_environment,
            _apartment: apartment,
        };
        if let Some(ssh) = &webview.ssh {
            ssh.subscribe(&webview.inbox);
            return Ok(webview);
        }
        let profile =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
                .join("laztty")
                .join(profile_name);
        std::fs::create_dir_all(&profile).context("create the WebView2 user data directory")?;
        let inbox = Rc::downgrade(&webview.inbox);
        let completion = wv::CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |status, environment| {
                if let Some(inbox) = inbox.upgrade() {
                    inbox.post(Step::Environment(
                        status.and_then(|_| environment.ok_or_else(|| E_POINTER.into())),
                    ));
                }
                Ok(())
            },
        ));
        // SAFETY: `profile`, options, and completion handler are valid on this STA thread.
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(profile.as_path()),
                environment_options.as_ref(),
                &completion,
            )
        }
        .context("start the WebView2 Runtime")?;
        Ok(webview)
    }

    pub(crate) fn poll(&mut self) -> Result<Vec<FocusEvent>> {
        while let Some(step) = self.inbox.next.take() {
            match step {
                Step::Environment(environment) => {
                    self.begin_controller(environment.context("create the WebView2 environment")?)?;
                }
                Step::Controller(controller) => {
                    self.attach(controller.context("create the WebView2 composition controller")?)?;
                }
                Step::ScriptRegistered(index, result) => {
                    result.context("register the WebView2 preload script")?;
                    self.register_next_script(index + 1)?;
                }
                Step::Navigation(status) => {
                    if let Some(status) = status.context("read WebView2 navigation result")? {
                        if self.protocol().is_some() {
                            // Keep the controller and its history available for another navigation.
                            continue;
                        }
                        let page = match &self.source {
                            Source::Local(page) => {
                                page.directory().join(&page.entry).display().to_string()
                            }
                            Source::Protocol(_) => self.entry_url.to_string(),
                        };
                        anyhow::bail!("WebView2 could not load {} (status {})", page, status.0);
                    }
                    if !self.ready {
                        self.apply_placement(self.placement, true, None)?;
                        self.ready = true;
                    }
                }
            }
        }
        if !self.ready
            && self
                .protocol()
                .is_some_and(|page| page.document_available())
        {
            self.apply_placement(self.placement, true, None)?;
            self.ready = true;
        }
        Ok(self.inbox.focus_events.take())
    }

    pub(crate) fn asset_reply(&self, request: u64, mime: String, bytes: Vec<u8>, status: u16) {
        if let Some(page) = self.protocol() {
            page.asset_reply(request, mime, bytes, status);
        }
    }

    pub(crate) fn page_ready(&self) -> bool {
        self.ready && self.protocol().is_none_or(|page| page.document_ready())
    }

    pub(crate) fn controller_ready(&self) -> bool {
        self.live.is_some() && self.protocol().is_none_or(|page| page.controller_ready())
    }

    pub(crate) fn drain_protocol_events(&self) -> Vec<NativePageEvent> {
        self.protocol().map_or_else(Vec::new, |page| page.drain())
    }

    pub(crate) fn send_page_reply(&self, page_req: &str, outcome: &PageOutcome) -> Result<()> {
        let (page, view) = self.live_protocol()?;
        page.send_reply(view, page_req, outcome)
            .context("send the Orzma page reply")
    }

    pub(crate) fn send_page_event(&self, event: &str, payload: &Value) -> Result<()> {
        ensure!(self.page_ready(), "Orzma WebView2 page is still loading");
        let (page, view) = self.live_protocol()?;
        page.send_event(view, event, payload)
            .context("send the Orzma page event")
    }

    pub(crate) fn navigate(&mut self, navigation: &Navigation) -> Result<()> {
        let (page, view) = self.live_protocol()?;
        page.navigate(view, navigation)
    }

    pub(crate) fn set_forward_keys(&self, keys: &[ForwardChord]) {
        if let Some(page) = self.protocol() {
            page.set_forward_keys(keys, self.live.as_ref().map(|live| &live.view), &self.inbox);
        }
    }

    pub(crate) fn set_shortcuts(&self, resolve: ShortcutResolver) {
        self.inbox.shortcuts.replace(Some(resolve));
    }

    pub(crate) fn set_input_focus(&self, owned: bool) {
        self.inbox
            .update_input_focus(|focus| focus.owned = owned, self.protocol().map(Rc::as_ref));
    }

    pub(crate) fn has_native_focus(&self) -> bool {
        self.inbox.input_focus.get().native
    }

    pub(crate) fn set_modal_shortcuts(&self, keys: &[PrintableShortcut]) {
        self.inbox.set_modal_shortcuts(keys);
    }

    pub(crate) fn take_shortcuts(&self) -> Vec<(Action, u16, bool)> {
        self.inbox.shortcut_actions.take()
    }

    fn protocol(&self) -> Option<&Rc<ProtocolPage>> {
        match &self.source {
            Source::Local(_) => None,
            Source::Protocol(page) => Some(page),
        }
    }

    fn live_protocol(&self) -> Result<(&ProtocolPage, &ICoreWebView2)> {
        let page = self.protocol().context("not an Orzma WebView2 page")?;
        ensure!(
            self.controller_ready(),
            "Orzma WebView2 controller is still loading"
        );
        let live = self
            .live
            .as_ref()
            .context("Orzma WebView2 page is closed")?;
        Ok((page, &live.view))
    }

    fn begin_controller(&mut self, environment: ICoreWebView2Environment) -> Result<()> {
        let inbox = Rc::downgrade(&self.inbox);
        let ssh = self.ssh.clone();
        let creating = ssh.as_ref().map(ssh::Attachment::creating);
        let completion = wv::CreateCoreWebView2CompositionControllerCompletedHandler::create(
            Box::new(move |status, composition| {
                let _creating = creating;
                let controller = status
                    .and_then(|_| composition.ok_or_else(|| E_POINTER.into()))
                    .and_then(Controller::new)
                    .and_then(|mut controller| {
                        if let Some(attachment) = &ssh {
                            controller.lease = Some(attachment.controller(&controller.base)?);
                        }
                        Ok(controller)
                    });
                // The controller closes on drop even if the window has already closed.
                if let Some(inbox) = inbox.upgrade() {
                    inbox.post(Step::Controller(controller));
                }
                Ok(())
            }),
        );
        let environment3: ICoreWebView2Environment3 = environment.cast()?;
        // SAFETY: `environment3`, `self.hwnd`, and `completion` are live on this STA thread.
        let started =
            unsafe { environment3.CreateCoreWebView2CompositionController(self.hwnd, &completion) };
        started.context("start the WebView2 composition controller")?;
        self._environment = Some(environment);
        Ok(())
    }

    fn attach(&mut self, controller: Controller) -> Result<()> {
        // SAFETY: `controller.base` is a live WebView2 controller on this STA.
        let view = unsafe { controller.base.CoreWebView2()? };
        // SAFETY: `controller` and `self.overlay` visual are live COM objects on this STA.
        unsafe {
            controller.base.SetIsVisible(false)?;
            controller
                .composition
                .SetRootVisualTarget(self.overlay.visual())?;
        }
        match &self.source {
            Source::Local(page) => configure_local_page(&view, page, &self.entry_url, &self.inbox)
                .context("configure the local WebView2 page")?,
            Source::Protocol(page) => {
                let controller2: ICoreWebView2Controller2 = controller.base.cast()?;
                // SAFETY: `controller2` is a live `ICoreWebView2Controller2` on this STA.
                unsafe {
                    controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                        A: 0,
                        R: 0,
                        G: 0,
                        B: 0,
                    })?;
                }
                let environment = self
                    ._environment
                    .as_ref()
                    .context("missing WebView2 environment")?;
                page.configure(&view, environment, &self.inbox)
                    .context("configure the Orzma WebView2 page")?;
            }
        }
        self.inbox.keyboard_frames.attach(
            &view,
            &self.inbox,
            self.protocol().cloned(),
            self.entry_url.origin(),
        )?;
        configure_focus(
            self.hwnd,
            &controller.base,
            &self.inbox,
            self.protocol().cloned(),
        )
        .context("register WebView2 focus events")?;
        self.live = Some(Live { controller, view });
        self.apply_placement(self.placement, false, None)?;
        self.register_next_script(0)
    }

    fn register_next_script(&self, index: usize) -> Result<()> {
        let live = self.live.as_ref().context("missing WebView2 controller")?;
        let script = if self.protocol().is_some_and(|page| page.offline()) {
            None
        } else if index == 0 {
            Some(protocol::printable_script(
                &self.inbox,
                self.protocol().map(Rc::as_ref),
            ))
        } else {
            self.protocol().and_then(|page| page.script(index - 1))
        };
        if let Some(script) = script {
            let inbox = Rc::downgrade(&self.inbox);
            let completion = wv::AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(
                Box::new(move |status, _| {
                    if let Some(inbox) = inbox.upgrade() {
                        inbox.post(Step::ScriptRegistered(index, status));
                    }
                    Ok(())
                }),
            );
            // SAFETY: `live.view` and `completion` are live COM objects on this STA.
            unsafe {
                live.view
                    .AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), &completion)?
            };
        } else if let Some(page) = self.protocol() {
            page.start_navigation(&live.view)?;
        } else {
            self.reload()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
