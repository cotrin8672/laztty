mod assets;
mod frames;
mod handlers;
mod keys;
mod shortcuts;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
#[cfg(test)]
use std::sync::Arc;

use crate::session_wire::NativePageEvent;
use anyhow::{Context, Result, ensure};
use laztty_surface::{ForwardChord, Navigation, PageOutcome};
use serde_json::{Value, json};
use url::Url;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{Foundation::E_POINTER, System::Com::CoCreateGuid},
    core::{BOOL, HSTRING, Interface},
};

use self::{
    assets::ResourceResponses,
    keys::ForwardKeys,
    shortcuts::{
        PRINTABLE_KEY_KIND, PRINTABLE_KEYS_CHANNEL, SHORTCUT_KEY_KIND, handle_shortcut_json,
        shortcut_capture,
    },
};
use super::{Inbox, Step, configure_page_settings};
use crate::page_asset::matches_registration;
pub(super) use frames::KeyboardFrames;
pub(super) use shortcuts::{
    accelerator_handler, handle_shortcut_message, printable_script, update_shortcut_capture,
};

// Exact upstream source at orzma 32c3f49e (MIT, tools/Orzma-LICENSE.txt).
const ORZMA_BRIDGE: &str = include_str!("orzma_bridge.js");
const BRIDGE_TRANSPORT: &str = include_str!("protocol/transport.js");
const MAX_PAGE_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_QUEUED_EVENTS: usize = 256;

fn top_frame_preload(scripts: &[String]) -> String {
    format!("if (window === window.top) {{\n{}\n}}", scripts.join("\n"))
}

enum Site {
    Registered(String),
    Remote,
}

impl Site {
    fn for_registration(url: &Url, handle: &str, ssh: bool) -> Result<Self> {
        if matches_registration(url, handle) {
            return Ok(Self::Registered(handle.to_owned()));
        }
        ensure!(
            !ssh,
            "SSH WebViews require registered inline HTML or a directory. URL pages cannot be isolated from services on this PC."
        );
        ensure!(Self::Remote.allows(url), "invalid Orzma page URL");
        Ok(Self::Remote)
    }

    fn allows(&self, url: &Url) -> bool {
        match self {
            Self::Registered(handle) => matches_registration(url, handle),
            Self::Remote => matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        }
    }
}

pub(super) struct ProtocolPage {
    site: Site,
    ssh: bool,
    offline: bool,
    offline_navigation_started: Cell<bool>,
    url: Url,
    bridged: bool,
    preload: Vec<String>,
    resources: ResourceResponses,
    printable_nonce: String,
    forward_keys: RefCell<ForwardKeys>,
    events: RefCell<Vec<NativePageEvent>>,
    queued_message_bytes: Cell<usize>,
    scripts_ready: Cell<bool>,
    loading: Cell<bool>,
    document_available: Cell<bool>,
    navigation_id: Cell<Option<u64>>,
    error_page: Cell<bool>,
}

impl ProtocolPage {
    pub(super) fn new(surface: &crate::session_wire::Surface, ssh: bool) -> Result<Self> {
        let spec = &surface.spec;
        let registered = Url::parse(spec.url()).context("parse the Orzma page URL")?;
        let site = Site::for_registration(&registered, spec.handle().as_str(), ssh)?;
        if surface.apc_offline {
            // Legacy SSH WebView consent is not consent for the new APC profile.
            ensure!(!ssh, "offline APC is not available to SSH attachments");
            ensure!(
                matches!(site, Site::Registered(_))
                    && surface.url.is_none()
                    && !spec.bridged()
                    && spec.preload().is_empty()
                    && surface.keys.is_empty(),
                "offline APC requires an unbridged registered entry"
            );
        }
        let url = match surface.url.as_deref() {
            None => registered,
            Some(latest) => Url::parse(latest).context("parse the latest Orzma page URL")?,
        };
        ensure!(site.allows(&url), "invalid Orzma page URL");
        let mut keys = ForwardKeys::default();
        keys.replace(&surface.keys);
        Ok(Self {
            site,
            ssh,
            offline: surface.apc_offline,
            offline_navigation_started: Cell::default(),
            url,
            bridged: spec.bridged(),
            preload: spec.preload().to_vec(),
            resources: ResourceResponses::default(),
            printable_nonce: format!(
                "{:032x}",
                // SAFETY: `CoCreateGuid` has no pointer preconditions.
                unsafe { CoCreateGuid()? }.to_u128()
            ),
            forward_keys: RefCell::new(keys),
            events: RefCell::default(),
            queued_message_bytes: Cell::default(),
            scripts_ready: Cell::default(),
            loading: Cell::default(),
            document_available: Cell::default(),
            navigation_id: Cell::default(),
            error_page: Cell::default(),
        })
    }

    pub(super) fn offline(&self) -> bool {
        self.offline
    }

    pub(super) fn entry(&self) -> &Url {
        &self.url
    }

    pub(super) fn controller_ready(&self) -> bool {
        self.scripts_ready.get()
    }

    pub(super) fn document_ready(&self) -> bool {
        self.document_available.get() && !self.loading.get()
    }

    pub(super) fn document_available(&self) -> bool {
        self.document_available.get()
    }

    pub(super) fn start_navigation(&self, view: &ICoreWebView2) -> windows::core::Result<()> {
        self.scripts_ready.set(true);
        // SAFETY: `view` is a live `ICoreWebView2` on this STA.
        unsafe { view.Navigate(&HSTRING::from(self.url.as_str())) }
    }

    pub(super) fn environment_options(ssh: bool) -> ICoreWebView2EnvironmentOptions {
        let scheme = wv::CoreWebView2CustomSchemeRegistration::new("orzma".into());
        let options = wv::CoreWebView2EnvironmentOptions::default();
        // SAFETY: `scheme` and `options` are uniquely owned COM objects configured before handing to WebView2.
        unsafe {
            // These options are private until they are passed to WebView2.
            options.set_exclusive_user_data_folder_access(ssh);
            scheme.set_treat_as_secure(true);
            scheme.set_has_authority_component(true);
            options.set_scheme_registrations(vec![Some(scheme.into())]);
        }
        options.into()
    }

    pub(super) fn script(&self, index: usize) -> Option<String> {
        if self.bridged && index == 0 {
            return Some(format!(
                "({BRIDGE_TRANSPORT})(function () {{\n{ORZMA_BRIDGE}\n}});"
            ));
        }
        (index == usize::from(self.bridged) && !self.preload.is_empty())
            .then(|| top_frame_preload(&self.preload))
    }

    pub(super) fn configure(
        self: &Rc<Self>,
        view: &ICoreWebView2,
        environment: &ICoreWebView2Environment,
        inbox: &Rc<Inbox>,
    ) -> windows::core::Result<()> {
        let navigation = self.navigation_handler(true);
        let frame_navigation = self.navigation_handler(false);
        let popups = wv::NewWindowRequestedEventHandler::create(Box::new(|_, args| {
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe { args.ok_or(E_POINTER)?.SetHandled(true) }
        }));
        let permission = wv::PermissionRequestedEventHandler::create(Box::new(|_, args| {
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe {
                args.ok_or(E_POINTER)?
                    .SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            }
        }));
        let content_loading = self.content_loading();
        let completion = self.navigation_completion(Rc::downgrade(inbox));
        let resource = self.resource_handler(environment.clone(), Rc::downgrade(inbox));
        let mut token = 0;
        // The protected keyboard callback also runs on pages without the Orzma bridge.
        configure_page_settings(view, !self.offline)?;
        if self.ssh || self.offline {
            super::ssh::restrict(view)?;
        }
        // SAFETY: `view` and all event handlers are live COM objects on this STA.
        unsafe {
            view.add_NavigationStarting(&navigation, &mut token)?;
            view.add_FrameNavigationStarting(&frame_navigation, &mut token)?;
            view.add_NewWindowRequested(&popups, &mut token)?;
            view.add_PermissionRequested(&permission, &mut token)?;
            view.add_ContentLoading(&content_loading, &mut token)?;
            if let Ok(view2) = view.cast::<ICoreWebView2_2>() {
                let dom_loaded = self.dom_loaded(Rc::downgrade(inbox));
                view2.add_DOMContentLoaded(&dom_loaded, &mut token)?;
            }
            view.add_NavigationCompleted(&completion, &mut token)?;
            view.add_WebResourceRequested(&resource, &mut token)?;
            let scheme = HSTRING::from(if self.ssh || self.offline {
                "*"
            } else {
                "orzma://*"
            });
            if let Ok(view22) = view.cast::<ICoreWebView2_22>() {
                view22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &scheme,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?;
            } else {
                if self.ssh || self.offline {
                    return Err(windows::Win32::Foundation::E_NOINTERFACE.into());
                }
                view.AddWebResourceRequestedFilter(&scheme, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
            }
            if !self.offline {
                view.add_WebMessageReceived(
                    &self.message_handler(Rc::downgrade(inbox)),
                    &mut token,
                )?;
            }
            if self.bridged && matches!(self.site, Site::Remote) {
                view.add_SourceChanged(&self.source_handler(Rc::downgrade(inbox)), &mut token)?;
            }
        }
        Ok(())
    }

    pub(super) fn discard_input(&self) {
        self.events
            .borrow_mut()
            .retain(|event| !matches!(event, NativePageEvent::ForwardKey { .. }));
        self.forward_keys.borrow_mut().discard_pressed();
    }

    fn has_room(&self, bytes: usize) -> bool {
        self.events.borrow().len() < MAX_QUEUED_EVENTS
            && bytes <= MAX_PAGE_MESSAGE - self.queued_message_bytes.get()
    }

    fn post(&self, event: NativePageEvent, bytes: usize, inbox: &Inbox) {
        self.events.borrow_mut().push(event);
        self.queued_message_bytes
            .set(self.queued_message_bytes.get() + bytes);
        (inbox.wake)();
    }

    pub(super) fn drain(&self) -> Vec<NativePageEvent> {
        self.queued_message_bytes.set(0);
        self.events.take()
    }

    pub(super) fn set_forward_keys(
        &self,
        keys: &[ForwardChord],
        view: Option<&ICoreWebView2>,
        inbox: &Inbox,
    ) {
        self.forward_keys.borrow_mut().replace(keys);
        if let Some(view) = view
            && let Err(error) = self.send_printable_keys(view, inbox)
        {
            tracing::warn!("update WebView2 printable keys: {error}");
        }
    }

    fn send_printable_keys(
        &self,
        view: &ICoreWebView2,
        inbox: &Inbox,
    ) -> windows::core::Result<()> {
        let rules = self.forward_keys.borrow().printable_rules();
        inbox.keyboard_frames.update(PRINTABLE_KEYS_CHANNEL, &rules);
        post_message(view, PRINTABLE_KEYS_CHANNEL, rules)
    }

    pub(super) fn send_reply(
        &self,
        view: &ICoreWebView2,
        page_req: &str,
        outcome: &PageOutcome,
    ) -> windows::core::Result<()> {
        if !self.bridged {
            return Ok(());
        }
        let frame = match outcome {
            Ok(value) => json!({ "reqId": page_req, "ok": true, "value": value }),
            Err(error) => json!({ "reqId": page_req, "ok": false, "error": error }),
        };
        post_message(view, "orzma", frame)
    }

    pub(super) fn send_event(
        &self,
        view: &ICoreWebView2,
        event: &str,
        payload: &Value,
    ) -> windows::core::Result<()> {
        if !self.bridged {
            return Ok(());
        }
        post_message(
            view,
            "orzma.event",
            json!({ "event": event, "payload": payload }),
        )
    }

    pub(super) fn navigate(&self, view: &ICoreWebView2, navigation: &Navigation) -> Result<()> {
        ensure!(!self.offline, "offline APC navigation is disabled");
        match navigation {
            Navigation::To(url) => {
                let url = Url::parse(url)?;
                ensure!(
                    matches!(self.site, Site::Remote) && self.site.allows(&url),
                    "unapproved Orzma navigation"
                );
                // SAFETY: `view` is a live `ICoreWebView2` on this STA.
                unsafe { view.Navigate(&HSTRING::from(url.as_str()))? };
            }
            Navigation::Reload => {
                // SAFETY: `view` is a live `ICoreWebView2` on this STA.
                unsafe { view.Reload()? }
            }
            Navigation::Back | Navigation::Forward => {
                let mut available = BOOL::default();
                // SAFETY: `view` is a live `ICoreWebView2` on this STA.
                unsafe {
                    if *navigation == Navigation::Back {
                        view.CanGoBack(&mut available)?;
                        if available.as_bool() {
                            view.GoBack()?;
                        }
                    } else {
                        view.CanGoForward(&mut available)?;
                        if available.as_bool() {
                            view.GoForward()?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn post_message(view: &ICoreWebView2, channel: &str, frame: Value) -> windows::core::Result<()> {
    let message = json!({ "channel": channel, "frame": frame }).to_string();
    // SAFETY: `view` is a live `ICoreWebView2` on this STA.
    unsafe { view.PostWebMessageAsJson(&HSTRING::from(message)) }
}

#[cfg(test)]
mod tests;

// Offline navigation is single-use and only the host-selected top document
// may use it. In particular a later completion does not reopen this latch.
fn allow_offline_navigation(entry: &Url, started: &Cell<bool>, top: bool, uri: &str) -> bool {
    top && uri == entry.as_str() && !started.replace(true)
}

#[cfg(test)]
#[test]
fn offline_navigation_is_single_use_and_exact() {
    let entry = Url::parse("orzma://test/index.html").unwrap();
    let started = Cell::default();
    assert!(!allow_offline_navigation(
        &entry,
        &started,
        false,
        entry.as_str()
    ));
    assert!(!allow_offline_navigation(
        &entry,
        &started,
        true,
        "orzma://test/other.html"
    ));
    assert!(allow_offline_navigation(
        &entry,
        &started,
        true,
        entry.as_str()
    ));
    assert!(!allow_offline_navigation(
        &entry,
        &started,
        true,
        entry.as_str()
    ));
}
