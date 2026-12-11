mod messages;
mod protocol;

use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, ensure};
use laztty_core::KeyModifiers;
use laztty_render::CompositionOverlay;
use laztty_surface::{ForwardChord, MountSpec, Navigation, PageOutcome};
use serde_json::Value;
use url::{Origin, Url};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, POINT, RECT},
        Graphics::Direct2D::Common::D2D_RECT_F,
        System::Com::CoCreateGuid,
    },
    core::{BOOL, HSTRING, Interface, PCWSTR},
};

use crate::config::{Action, PrintableShortcut, Shortcut};
use crate::gui::ComApartment;
use messages::{read_form_submission, read_string};
pub(crate) use protocol::{AssetSource, NativePageEvent};
use protocol::{KeyboardFrames, ProtocolPage};

pub(crate) type ShortcutResolver =
    Rc<dyn Fn(u16, KeyModifiers, bool) -> (Shortcut, Option<Vec<PrintableShortcut>>)>;

#[derive(Clone, Debug)]
pub(crate) struct Page {
    directory: PathBuf,
    entry: PathBuf,
}

impl Page {
    pub(crate) fn new(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)
            .with_context(|| format!("resolve WebView2 HTML file {}", path.display()))?;
        let directory = path.parent().context("HTML file has no parent directory")?;
        Self::from_directory(directory, &path)
    }

    pub(crate) fn from_directory(directory: &Path, path: &Path) -> Result<Self> {
        ensure!(
            path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
            }),
            "WebView2 requires a local .html or .htm file: {}",
            path.display()
        );
        let metadata = path
            .metadata()
            .with_context(|| format!("open WebView2 HTML file {}", path.display()))?;
        ensure!(
            metadata.is_file(),
            "expected an HTML file: {}",
            path.display()
        );
        let entry = path
            .strip_prefix(directory)
            .context("HTML entry is outside the mapped directory")?;
        Ok(Self {
            // Extended Windows paths do not normalize separators in nested WebView2 asset URLs.
            directory: dunce::simplified(directory).to_path_buf(),
            entry: entry.to_path_buf(),
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn url(&self, host: &str) -> Result<Url> {
        let mut url = Url::parse(&format!("https://{host}/"))?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow!("invalid WebView2 asset origin"))?;
            for component in self.entry.components() {
                let std::path::Component::Normal(segment) = component else {
                    anyhow::bail!("HTML entry must be inside the mapped directory");
                };
                segments.push(
                    segment
                        .to_str()
                        .context("HTML entry must be valid Unicode")?,
                );
            }
        }
        Ok(url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// The entire viewport, in physical pixels relative to the terminal HWND.
    pub bounds: RECT,
    /// The visible part of the viewport, in physical pixels relative to the visual.
    pub clip: RECT,
}

impl Placement {
    fn has_visible_area(self) -> bool {
        self.clip.left < self.clip.right && self.clip.top < self.clip.bottom
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FocusEvent {
    GotFocus,
    LostFocus,
    MoveFocusRequested,
}

struct Controller {
    composition: ICoreWebView2CompositionController,
    base: ICoreWebView2Controller,
}

impl Controller {
    fn new(composition: ICoreWebView2CompositionController) -> windows::core::Result<Self> {
        Ok(Self {
            base: composition.cast()?,
            composition,
        })
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // SAFETY: `self.composition` and `self.base` are live WebView2 COM objects on this STA.
        unsafe {
            let _ = self.composition.SetRootVisualTarget(None);
            let _ = self.base.Close();
        }
    }
}

struct Live {
    controller: Controller,
    view: ICoreWebView2,
}

enum Step {
    Environment(windows::core::Result<ICoreWebView2Environment>),
    Controller(windows::core::Result<Controller>),
    ScriptRegistered(usize, windows::core::Result<()>),
    Navigation(windows::core::Result<Option<COREWEBVIEW2_WEB_ERROR_STATUS>>),
}

#[derive(Default)]
struct FormInbox {
    received: Cell<bool>,
    submission: Cell<Option<Result<Value>>>,
}

#[derive(Clone, Copy, Default)]
struct InputFocus {
    owned: bool,
    native: bool,
    generation: u64,
}

impl InputFocus {
    fn lease(self) -> Option<u64> {
        (self.owned && self.native).then_some(self.generation)
    }
}

struct Inbox {
    next: Cell<Option<Step>>,
    focus_events: RefCell<Vec<FocusEvent>>,
    form: Option<FormInbox>,
    shortcuts: RefCell<Option<ShortcutResolver>>,
    shortcut_actions: RefCell<Vec<(Action, u16, bool)>>,
    shortcut_nonce: String,
    keyboard_frames: KeyboardFrames,
    input_focus: Cell<InputFocus>,
    shortcut_leader_until: Cell<u64>,
    modal_shortcuts: RefCell<Vec<PrintableShortcut>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Inbox {
    fn post(&self, step: Step) {
        // Environment and controller creation each await the preceding step.
        // Once attached, only the most recent navigation result matters.
        self.next.set(Some(step));
        (self.wake)();
    }

    fn post_focus(&self, event: FocusEvent) {
        self.focus_events.borrow_mut().push(event);
        (self.wake)();
    }

    fn resolve_shortcut(
        &self,
        vk: u16,
        repeated: bool,
        modifiers: impl FnOnce() -> KeyModifiers,
    ) -> Shortcut {
        let Some(resolve) = self.shortcuts.borrow().clone() else {
            return Shortcut::Pass;
        };
        let (shortcut, capture) = resolve(vk, modifiers(), repeated);
        if let Some(keys) = capture {
            self.set_modal_shortcuts(&keys);
        }
        shortcut
    }

    fn set_modal_shortcuts(&self, keys: &[PrintableShortcut]) {
        if self.modal_shortcuts.borrow().as_slice() == keys {
            return;
        }
        self.modal_shortcuts.replace(keys.to_vec());
        if let Some(view) = self.keyboard_frames.view() {
            protocol::update_shortcut_capture(view, self);
        }
    }

    fn post_shortcut(&self, action: Action, repeats: u16, repeated: bool) {
        self.shortcut_actions
            .borrow_mut()
            .push((action, repeats, repeated));
        (self.wake)();
    }

    fn input_lease(&self) -> Option<u64> {
        self.input_focus.get().lease()
    }

    fn accepts_input(&self, lease: &str) -> bool {
        self.input_lease()
            .is_some_and(|current| lease.parse::<u64>() == Ok(current))
    }

    fn update_input_focus(
        &self,
        change: impl FnOnce(&mut InputFocus),
        page: Option<&ProtocolPage>,
    ) {
        let mut focus = self.input_focus.get();
        let previous = focus.lease();
        change(&mut focus);
        if previous.is_none() && focus.lease().is_some() {
            focus.generation = focus.generation.wrapping_add(1);
        }
        self.input_focus.set(focus);
        if previous == focus.lease() {
            return;
        }
        if focus.lease().is_none() {
            self.shortcut_leader_until.set(0);
            self.shortcut_actions.borrow_mut().clear();
            if let Some(page) = page {
                page.discard_input();
            }
        }
        if let Some(view) = self.keyboard_frames.view() {
            protocol::update_shortcut_capture(view, self);
        }
    }
}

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

    pub(crate) fn start_form(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        page: Page,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_source(
            hwnd,
            overlay,
            Source::Local(page),
            wake,
            Some(FormInbox::default()),
        )
    }

    pub(crate) fn start_protocol(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        spec: &MountSpec,
        asset: Option<Arc<AssetSource>>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let page = Rc::new(ProtocolPage::new(spec, asset)?);
        Self::start_source(hwnd, overlay, Source::Protocol(page), wake, None)
    }

    fn start_source(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        source: Source,
        wake: impl Fn() + Send + Sync + 'static,
        form: Option<FormInbox>,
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
                    Some(ProtocolPage::environment_options()),
                )
            }
        };
        let profile =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
                .join("laztty")
                .join(profile_name);
        std::fs::create_dir_all(&profile).context("create the WebView2 user data directory")?;
        let webview = Self {
            inbox: Rc::new(Inbox {
                next: Cell::new(None),
                focus_events: RefCell::new(Vec::new()),
                form,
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
            _apartment: apartment,
        };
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
        if let Some(page) = self.protocol() {
            page.poll_resources();
        }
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

    pub(crate) fn pop_submission(&self) -> Option<Result<Value>> {
        self.inbox.form.as_ref()?.submission.take()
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
        let completion = wv::CreateCoreWebView2CompositionControllerCompletedHandler::create(
            Box::new(move |status, composition| {
                let controller = status
                    .and_then(|_| composition.ok_or_else(|| E_POINTER.into()))
                    .and_then(Controller::new);
                // The controller closes on drop even if the window has already closed.
                if let Some(inbox) = inbox.upgrade() {
                    inbox.post(Step::Controller(controller));
                }
                Ok(())
            }),
        );
        let environment3: ICoreWebView2Environment3 = environment.cast()?;
        // SAFETY: `environment3`, `self.hwnd`, and `completion` are live on this STA thread.
        unsafe { environment3.CreateCoreWebView2CompositionController(self.hwnd, &completion) }
            .context("start the WebView2 composition controller")?;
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
            Source::Local(page) => self
                .configure_local_page(&view, page)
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
        self.configure_focus(&controller.base)
            .context("register WebView2 focus events")?;
        self.live = Some(Live { controller, view });
        self.apply_placement(self.placement, false, None)?;
        self.register_next_script(0)
    }

    fn register_next_script(&self, index: usize) -> Result<()> {
        let live = self.live.as_ref().context("missing WebView2 controller")?;
        let script = if index == 0 {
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

    fn configure_local_page(&self, view: &ICoreWebView2, page: &Page) -> windows::core::Result<()> {
        let local_origin = self.entry_url.origin();
        let navigation_origin = local_origin.clone();
        let navigation = wv::NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            let uri = read_string(|value| unsafe { args.Uri(value) })?;
            if !allows_local_page(&uri, &navigation_origin) {
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.SetCancel(true)? };
            }
            Ok(())
        }));
        let popups = wv::NewWindowRequestedEventHandler::create(Box::new(|_, args| {
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe { args.ok_or(E_POINTER)?.SetHandled(true) }
        }));
        let completion = navigation_completion(Rc::downgrade(&self.inbox));
        let mut token = 0;
        let view3: ICoreWebView2_3 = view.cast()?;
        configure_page_settings(view, true)?;
        // SAFETY: `view` and all handlers are live COM objects on this STA.
        unsafe {
            view.add_NavigationStarting(&navigation, &mut token)?;
            view.add_FrameNavigationStarting(&navigation, &mut token)?;
            view.add_NewWindowRequested(&popups, &mut token)?;
            view.add_NavigationCompleted(&completion, &mut token)?;
            let submission = form_submission_handler(Rc::downgrade(&self.inbox), local_origin);
            view.add_WebMessageReceived(&submission, &mut token)?;
            view3.SetVirtualHostNameToFolderMapping(
                &HSTRING::from(self.entry_url.host_str().ok_or(E_POINTER)?),
                &HSTRING::from(page.directory()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
            )?;
        }
        Ok(())
    }

    fn configure_focus(&self, controller: &ICoreWebView2Controller) -> windows::core::Result<()> {
        let inbox = Rc::downgrade(&self.inbox);
        let key_input =
            protocol::accelerator_handler(self.hwnd, inbox.clone(), self.protocol().cloned());
        let got_focus = focus_handler(
            inbox.clone(),
            self.protocol().cloned(),
            FocusEvent::GotFocus,
        );
        let lost_focus = focus_handler(
            inbox.clone(),
            self.protocol().cloned(),
            FocusEvent::LostFocus,
        );
        let move_focus = wv::MoveFocusRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(inbox) = inbox.upgrade() {
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.ok_or(E_POINTER)?.SetHandled(true)? };
                // Return the focus after the COM callback has completed.
                inbox.post_focus(FocusEvent::MoveFocusRequested);
            }
            Ok(())
        }));
        // Close releases these handlers with the controller.
        let mut token = 0;
        // SAFETY: `controller` and focus handlers are live COM objects on this STA.
        unsafe {
            controller.add_GotFocus(&got_focus, &mut token)?;
            controller.add_LostFocus(&lost_focus, &mut token)?;
            controller.add_MoveFocusRequested(&move_focus, &mut token)?;
            controller.add_AcceleratorKeyPressed(&key_input, &mut token)?;
        }
        Ok(())
    }

    pub(crate) fn placement(&self) -> Option<Placement> {
        self.placement
            .filter(|placement| self.ready && placement.has_visible_area())
    }

    pub(crate) fn focus(&self) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
            unsafe {
                live.controller
                    .base
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .context("move native focus into WebView2")?;
        }
        Ok(())
    }

    /// Receives Win32 mouse flags and a point relative to the full, unclipped viewport.
    pub(crate) fn mouse(&self, kind: u32, keys: u32, data: u32, x: i32, y: i32) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            // SAFETY: `live.controller.composition` is a live composition controller on this STA.
            unsafe {
                live.controller.composition.SendMouseInput(
                    COREWEBVIEW2_MOUSE_EVENT_KIND(kind as i32),
                    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(keys as i32),
                    data,
                    POINT { x, y },
                )
            }
            .context("send mouse input to WebView2")?;
        }
        Ok(())
    }

    pub(crate) fn place(&mut self, placement: Option<Placement>) -> Result<()> {
        if self.placement != placement {
            self.apply_placement(placement, self.ready, self.placement.map(|old| old.bounds))?;
            self.placement = placement;
        }
        Ok(())
    }

    pub(crate) fn resize_hidden(&mut self, (width, height): (u32, u32)) -> Result<()> {
        if self
            .placement
            .is_none_or(|placement| !placement.has_visible_area())
        {
            self.place(Some(Placement {
                bounds: RECT {
                    right: i32::try_from(width)?,
                    bottom: i32::try_from(height)?,
                    ..RECT::default()
                },
                clip: RECT::default(),
            }))?;
        }
        Ok(())
    }

    pub(crate) fn place_above(&self, sibling: &Self) -> Result<()> {
        self.overlay
            .place_above(&sibling.overlay)
            .context("order the WebView2 visual")
    }

    fn apply_placement(
        &self,
        placement: Option<Placement>,
        ready: bool,
        previous_bounds: Option<RECT>,
    ) -> Result<()> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        self.overlay.mark_changed();
        let mut visible = false;
        if let Some(placement) = placement {
            let Placement { bounds, clip } = placement;
            // Clipping a stable viewport during a split only changes its visual.
            if previous_bounds != Some(bounds) {
                // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
                unsafe { live.controller.base.SetBounds(bounds)? };
            }
            visible = placement.has_visible_area();
            if visible {
                let visual = self.overlay.visual();
                // SAFETY: `visual` is a live `IDCompositionVisual` owned by `self.overlay`.
                unsafe {
                    visual.SetOffsetX2(bounds.left as f32)?;
                    visual.SetOffsetY2(bounds.top as f32)?;
                    visual.SetClip2(&D2D_RECT_F {
                        left: clip.left as f32,
                        top: clip.top as f32,
                        right: clip.right as f32,
                        bottom: clip.bottom as f32,
                    })?;
                }
            }
        }
        // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
        unsafe { live.controller.base.SetIsVisible(ready && visible)? };
        Ok(())
    }

    pub(crate) fn parent_moved(&self) -> Result<()> {
        if let Some(live) = &self.live {
            // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
            unsafe { live.controller.base.NotifyParentWindowPositionChanged() }
                .context("update the WebView2 parent position")?;
        }
        Ok(())
    }

    pub(crate) fn reload(&self) -> Result<()> {
        if let Some(live) = &self.live {
            if let Some(page) = self.protocol() {
                if page.controller_ready() {
                    page.navigate(&live.view, &Navigation::Reload)?;
                }
                return Ok(());
            }
            // SAFETY: `live.view` is a live `ICoreWebView2` on this STA.
            unsafe {
                if self.ready {
                    live.view.Reload()
                } else {
                    live.view.Navigate(&HSTRING::from(self.entry_url.as_str()))
                }
            }
            .context("load the local WebView2 page")?;
        }
        Ok(())
    }
}

fn configure_page_settings(
    view: &ICoreWebView2,
    accepts_messages: bool,
) -> windows::core::Result<()> {
    // SAFETY: `view` is a live `ICoreWebView2` on this STA.
    unsafe {
        let settings = view.Settings()?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(accepts_messages)?;
        settings.SetIsBuiltInErrorPageEnabled(false)
    }
}

fn allows_local_page(uri: &str, origin: &Origin) -> bool {
    Url::parse(uri).is_ok_and(|url| url.scheme() == "https" && url.origin() == *origin)
}

fn form_submission_handler(
    inbox: Weak<Inbox>,
    origin: Origin,
) -> ICoreWebView2WebMessageReceivedEventHandler {
    wv::WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
        let Some(inbox) = inbox.upgrade() else {
            return Ok(());
        };
        let args = args.ok_or(E_POINTER)?;
        // SAFETY: `args` is a live COM event-args pointer on this STA.
        let source = read_string(|value| unsafe { args.Source(value) })?;
        if allows_local_page(&source, &origin) {
            let submission = read_form_submission(&args);
            if submission.as_ref().is_ok_and(|frame| {
                protocol::handle_shortcut_message(frame, sender.as_ref(), &inbox)
            }) {
                return Ok(());
            }
            if let Some(form) = inbox.form.as_ref().filter(|form| !form.received.get()) {
                form.received.set(true);
                form.submission.set(Some(submission));
                (inbox.wake)();
            }
        }
        Ok(())
    }))
}

fn focus_handler(
    inbox: Weak<Inbox>,
    page: Option<Rc<ProtocolPage>>,
    event: FocusEvent,
) -> ICoreWebView2FocusChangedEventHandler {
    wv::FocusChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(inbox) = inbox.upgrade() {
            inbox.update_input_focus(
                |focus| focus.native = matches!(event, FocusEvent::GotFocus),
                page.as_deref(),
            );
            inbox.post_focus(event);
        }
        Ok(())
    }))
}

fn navigation_completion(inbox: Weak<Inbox>) -> ICoreWebView2NavigationCompletedEventHandler {
    wv::NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
        if let Some(inbox) = inbox.upgrade() {
            let status = args
                .ok_or_else(|| E_POINTER.into())
                .and_then(|args| read_navigation_status(&args));
            if matches!(status, Ok(None))
                && let Some(sender) = sender
            {
                protocol::update_shortcut_capture(&sender, &inbox);
            }
            if !matches!(
                status,
                Ok(Some(COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED))
            ) {
                inbox.post(Step::Navigation(status));
            }
        }
        Ok(())
    }))
}

fn read_navigation_status(
    args: &ICoreWebView2NavigationCompletedEventArgs,
) -> windows::core::Result<Option<COREWEBVIEW2_WEB_ERROR_STATUS>> {
    let mut success = BOOL::default();
    // SAFETY: `args` is a live COM event-args pointer on this STA.
    unsafe { args.IsSuccess(&mut success)? };
    if success.as_bool() {
        return Ok(None);
    }
    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
    // SAFETY: `args` is a live COM event-args pointer on this STA.
    unsafe { args.WebErrorStatus(&mut status)? };
    Ok(Some(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_surface::MAX_EVENT;
    use messages::decode_form_submission;

    #[test]
    fn form_message_origin_matches_local_navigation() {
        let origin = Url::parse("https://page.laztty.invalid/form.html")
            .unwrap()
            .origin();
        assert!(allows_local_page(
            "https://page.laztty.invalid/form.html#result",
            &origin
        ));
        assert!(!allows_local_page(
            "https://page.laztty.invalid@other.invalid/form.html",
            &origin
        ));
        assert!(!allows_local_page(
            "blob:https://page.laztty.invalid/result",
            &origin
        ));
    }

    #[test]
    fn form_submission_decodes_japanese_json() {
        let json: Vec<u16> = r#"{"message":"日本語🗾"}"#.encode_utf16().collect();
        assert_eq!(
            decode_form_submission(&json).unwrap(),
            serde_json::json!({"message": "日本語🗾"})
        );
    }

    #[test]
    fn form_submission_rejects_invalid_json_and_oversized_utf8() {
        let invalid: Vec<u16> = "not JSON".encode_utf16().collect();
        assert!(decode_form_submission(&invalid).is_err());

        let oversized = format!("\"{}\"", "字".repeat(MAX_EVENT / 3 + 1));
        let oversized: Vec<u16> = oversized.encode_utf16().collect();
        assert!(oversized.len() < MAX_EVENT);
        assert!(decode_form_submission(&oversized).is_err());
    }

    #[test]
    fn local_page_url_escapes_the_file_name_as_one_segment() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("入力 #100%.HTML");
        std::fs::write(&file, "<!doctype html>").unwrap();
        let page = Page::new(&file).unwrap();
        assert_eq!(page.directory(), folder.path());
        assert_eq!(
            page.url("page.laztty.invalid").unwrap().as_str(),
            "https://page.laztty.invalid/%E5%85%A5%E5%8A%9B%20%23100%25.HTML"
        );
    }

    #[test]
    fn local_directory_mapping_keeps_parent_assets_reachable_from_a_nested_entry() {
        let folder = tempfile::tempdir().unwrap();
        let nested = folder.path().join("app #1");
        std::fs::create_dir(&nested).unwrap();
        let file = nested.join("index.html");
        std::fs::write(&file, "<!doctype html>").unwrap();
        let canonical_root = folder.path().canonicalize().unwrap();
        let page = Page::from_directory(&canonical_root, &file.canonicalize().unwrap()).unwrap();
        assert_eq!(page.directory(), dunce::simplified(&canonical_root));
        let url = page.url("page.laztty.invalid").unwrap();
        assert_eq!(url.path(), "/app%20%231/index.html");
        assert_eq!(url.join("../style.css").unwrap().path(), "/style.css");
    }
}
