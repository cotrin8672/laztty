mod handlers;
mod inbox;
mod messages;
mod offline;
mod protocol;
mod viewport;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use anyhow::{Context, Result};
use laztty_geometry::SurfacePlacement;
use laztty_render::CompositionOverlay;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::Foundation::{E_POINTER, HWND},
    core::Interface,
};

use crate::config::{Action, PrintableShortcut};
use crate::gui::ComApartment;
use handlers::{configure_focus, configure_page_settings, read_navigation_status};
use inbox::{Controller, Inbox, Live, Step};
use protocol::ProtocolPage;

pub(crate) use inbox::ShortcutResolver;
use offline::OfflineEnvironment;
pub(crate) use offline::finish_offline_shutdown;
#[derive(Clone, Copy)]
pub(crate) enum FocusEvent {
    GotFocus,
    LostFocus,
    MoveFocusRequested,
}

pub(crate) struct WebView {
    // Weak callback references stop waking the host once the inbox drops.
    inbox: Rc<Inbox>,
    live: Option<Live>,
    _environment: Option<ICoreWebView2Environment>,
    overlay: CompositionOverlay,
    hwnd: HWND,
    protocol: Rc<ProtocolPage>,
    placement: Option<SurfacePlacement>,
    ready: bool,
    // COM objects and the visual are released before uninitializing the STA.
    offline: Rc<offline::Attachment>,
    _offline_environment: OfflineEnvironment,
    _apartment: ComApartment,
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.protocol.cancel_resources();
    }
}

impl WebView {
    pub(crate) fn start_session(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        surface: &crate::session_wire::Surface,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let apartment = ComApartment::new().context("initialize WebView2 COM apartment")?;
        let protocol = Rc::new(ProtocolPage::new(surface)?);
        let offline_environment = OfflineEnvironment::default();
        let offline = offline_environment.attachment()?;
        let inbox = Rc::new(Inbox {
            next: Cell::new(None),
            focus_events: RefCell::new(Vec::new()),
            shortcuts: RefCell::default(),
            shortcut_actions: RefCell::default(),
            input_focus: Cell::default(),
            wake: Arc::new(wake),
        });
        offline.subscribe(&inbox);
        Ok(Self {
            inbox,
            live: None,
            _environment: None,
            overlay,
            hwnd: HWND(hwnd),
            protocol,
            placement: None,
            ready: false,
            offline,
            _offline_environment: offline_environment,
            _apartment: apartment,
        })
    }

    pub(crate) fn set_layer(&self, layer: laztty_render::WebViewLayer) -> Result<()> {
        Ok(self.overlay.set_layer(layer)?)
    }

    pub(crate) fn place_above(&self, sibling: &Self) -> Result<()> {
        Ok(self.overlay.place_above(&sibling.overlay)?)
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
                Step::Navigation(status) => {
                    if let Some(status) = status.context("read WebView2 navigation result")? {
                        anyhow::bail!(
                            "WebView2 could not load {} (status {})",
                            self.protocol.entry(),
                            status.0
                        );
                    }
                    if !self.ready {
                        self.apply_placement(self.placement, true, None)?;
                        self.ready = true;
                    }
                }
            }
        }
        if !self.ready && self.protocol.document_available() {
            self.apply_placement(self.placement, true, None)?;
            self.ready = true;
        }
        Ok(self.inbox.focus_events.take())
    }

    pub(crate) fn asset_reply(&self, request: u64, mime: String, bytes: Vec<u8>, status: u16) {
        self.protocol.asset_reply(request, mime, bytes, status);
    }

    pub(crate) fn drain_asset_requests(&self) -> Vec<u64> {
        self.protocol.drain_requests()
    }

    pub(crate) fn set_shortcuts(&self, resolve: ShortcutResolver) {
        self.inbox.shortcuts.replace(Some(resolve));
    }

    pub(crate) fn set_input_focus(&self, owned: bool) {
        self.inbox.update_input_focus(|focus| focus.owned = owned);
    }

    pub(crate) fn has_native_focus(&self) -> bool {
        self.inbox.input_focus.get().native
    }

    pub(crate) fn set_modal_shortcuts(&self, _keys: &[PrintableShortcut]) {}

    pub(crate) fn take_shortcuts(&self) -> Vec<(Action, u16, bool)> {
        self.inbox.shortcut_actions.take()
    }

    fn begin_controller(&mut self, environment: ICoreWebView2Environment) -> Result<()> {
        let inbox = Rc::downgrade(&self.inbox);
        let offline = Rc::clone(&self.offline);
        let creating = offline.creating();
        let completion = wv::CreateCoreWebView2CompositionControllerCompletedHandler::create(
            Box::new(move |status, composition| {
                let _creating = creating;
                let controller = status
                    .and_then(|_| composition.ok_or_else(|| E_POINTER.into()))
                    .and_then(Controller::new)
                    .and_then(|mut controller| {
                        controller.lease = Some(offline.controller(&controller.base)?);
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
        self.protocol
            .configure(&view, environment, &self.inbox)
            .context("configure the Orzma WebView2 page")?;
        configure_focus(self.hwnd, &controller.base, &self.inbox)
            .context("register WebView2 focus events")?;
        self.live = Some(Live { controller, view });
        self.apply_placement(self.placement, false, None)?;
        let live = self.live.as_ref().context("missing WebView2 controller")?;
        self.protocol.start_navigation(&live.view)?;
        Ok(())
    }
}
