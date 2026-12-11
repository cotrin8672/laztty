mod assets;
mod frames;
mod keys;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use laztty_core::KeyModifiers;
use laztty_surface::{ForwardChord, MountSpec, Navigation, PageOutcome};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND},
        System::Com::CoCreateGuid,
    },
    core::{BOOL, HSTRING, Interface},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use crate::{
    config::{PrintableShortcut, Shortcut},
    keyboard::is_window_close_chord,
};

use self::{
    assets::ResourceResponses,
    keys::{ForwardKeys, PrintableKey},
};
use super::{
    Inbox, Step, configure_page_settings,
    messages::{read_json_text, read_string},
    read_navigation_status,
};
pub(crate) use assets::AssetSource;
pub(super) use frames::KeyboardFrames;

// Exact upstream source at orzma 32c3f49e (MIT, tools/Orzma-LICENSE.txt).
const ORZMA_BRIDGE: &str = include_str!("orzma_bridge.js");
const BRIDGE_TRANSPORT: &str = include_str!("protocol/transport.js");
const PRINTABLE_KEYS_SCRIPT: &str = include_str!("protocol/printable_keys.js");
const PRINTABLE_KEYS_CHANNEL: &str = "laztty.printable-keys";
const PRINTABLE_KEY_KIND: &str = "laztty.printable-key";
const SHORTCUT_CAPTURE_CHANNEL: &str = "laztty.shortcut-capture";
const SHORTCUT_KEY_KIND: &str = "laztty.shortcut-key";
const MAX_PAGE_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_QUEUED_EVENTS: usize = 256;

fn top_frame_preload(scripts: &[String]) -> String {
    format!("if (window === window.top) {{\n{}\n}}", scripts.join("\n"))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
pub(crate) enum NativePageEvent {
    #[serde(rename = "orzma.call")]
    Call {
        #[serde(rename = "reqId")]
        page_req: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    #[serde(rename = "orzma.emit")]
    Emit {
        event: String,
        #[serde(default)]
        payload: Value,
    },
    #[serde(skip)]
    UrlChanged(String),
    #[serde(skip)]
    ForwardKey {
        chord: ForwardChord,
        scan: u8,
        repeats: u16,
        text: Option<char>,
    },
}

enum Site {
    Local {
        handle: String,
        assets: Arc<AssetSource>,
    },
    Remote,
}

impl Site {
    fn allows(&self, url: &Url) -> bool {
        match self {
            Self::Local { handle, .. } => {
                url.scheme() == "orzma"
                    && url.host_str() == Some(handle)
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
            }
            Self::Remote => matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        }
    }

    fn assets_for(&self, url: &Url) -> Option<Arc<AssetSource>> {
        match self {
            Self::Local { assets, .. } if self.allows(url) => Some(assets.clone()),
            _ => None,
        }
    }
}

pub(super) struct ProtocolPage {
    site: Site,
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
    pub(super) fn new(spec: &MountSpec, asset: Option<Arc<AssetSource>>) -> Result<Self> {
        let url = Url::parse(spec.url()).context("parse the Orzma page URL")?;
        let site = if url.scheme() == "orzma" {
            let handle = spec.handle().as_str().to_owned();
            let asset = asset.context("Orzma asset registration is unavailable")?;
            Site::Local {
                handle,
                assets: asset,
            }
        } else {
            Site::Remote
        };
        ensure!(site.allows(&url), "invalid Orzma page URL");
        let mut keys = ForwardKeys::default();
        keys.replace(spec.forward_keys());
        Ok(Self {
            site,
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

    pub(super) fn environment_options() -> ICoreWebView2EnvironmentOptions {
        let scheme = wv::CoreWebView2CustomSchemeRegistration::new("orzma".into());
        let options = wv::CoreWebView2EnvironmentOptions::default();
        // SAFETY: `scheme` and `options` are uniquely owned COM objects configured before handing to WebView2.
        unsafe {
            // These options are private until they are passed to WebView2.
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
        configure_page_settings(view, true)?;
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
            let scheme = HSTRING::from("orzma://*");
            if let Ok(view22) = view.cast::<ICoreWebView2_22>() {
                view22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &scheme,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?;
            } else {
                view.AddWebResourceRequestedFilter(&scheme, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
            }
            view.add_WebMessageReceived(&self.message_handler(Rc::downgrade(inbox)), &mut token)?;
            if self.bridged && matches!(self.site, Site::Remote) {
                view.add_SourceChanged(&self.source_handler(Rc::downgrade(inbox)), &mut token)?;
            }
        }
        Ok(())
    }

    fn navigation_handler(
        self: &Rc<Self>,
        top_document: bool,
    ) -> ICoreWebView2NavigationStartingEventHandler {
        let page = Rc::clone(self);
        wv::NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            let uri = read_string(|value| unsafe { args.Uri(value) })?;
            if !Url::parse(&uri).is_ok_and(|url| page.site.allows(&url)) {
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.SetCancel(true)? };
            } else if top_document {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                page.navigation_id.set(Some(id));
                page.error_page.set(false);
                page.loading.set(true);
            }
            Ok(())
        }))
    }

    fn content_loading(self: &Rc<Self>) -> ICoreWebView2ContentLoadingEventHandler {
        let page = Rc::clone(self);
        wv::ContentLoadingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            let mut id = 0;
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe { args.NavigationId(&mut id)? };
            if page.navigation_id.get() == Some(id) {
                let mut error = BOOL::default();
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.IsErrorPage(&mut error)? };
                page.document_available.set(false);
                page.error_page.set(error.as_bool());
            }
            Ok(())
        }))
    }

    fn dom_loaded(
        self: &Rc<Self>,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2DOMContentLoadedEventHandler {
        let page = Rc::clone(self);
        wv::DOMContentLoadedEventHandler::create(Box::new(move |sender, args| {
            if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                if page.navigation_id.get() == Some(id) && !page.error_page.get() {
                    page.document_loaded(sender.as_ref(), &inbox);
                    (inbox.wake)();
                }
            }
            Ok(())
        }))
    }

    fn document_loaded(&self, view: Option<&ICoreWebView2>, inbox: &Inbox) {
        self.loading.set(false);
        if !self.document_available.replace(true)
            && let Some(view) = view
        {
            update_shortcut_capture(view, inbox);
            if let Err(error) = self.send_printable_keys(view, inbox) {
                tracing::warn!("update WebView2 printable keys: {error}");
            }
        }
    }

    fn navigation_completion(
        self: &Rc<Self>,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2NavigationCompletedEventHandler {
        let page = Rc::clone(self);
        wv::NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
            if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                if page.navigation_id.get() == Some(id) {
                    page.navigation_id.set(None);
                    page.loading.set(false);
                    let status = read_navigation_status(&args);
                    if matches!(status, Ok(None)) {
                        page.document_loaded(sender.as_ref(), &inbox);
                    }
                    inbox.post(Step::Navigation(status));
                }
            }
            Ok(())
        }))
    }

    fn resource_handler(
        self: &Rc<Self>,
        environment: ICoreWebView2Environment,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2WebResourceRequestedEventHandler {
        let page = Rc::clone(self);
        wv::WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let (Some(args), Some(inbox)) = (args, inbox.upgrade()) else {
                return Ok(());
            };
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            let request = unsafe { args.Request()? };
            // SAFETY: `request` is a live `ICoreWebView2WebResourceRequest` on this STA.
            let method = read_string(|value| unsafe { request.Method(value) })?;
            // SAFETY: `request` is a live `ICoreWebView2WebResourceRequest` on this STA.
            let uri = read_string(|value| unsafe { request.Uri(value) })?;
            let asset = Url::parse(&uri).ok().and_then(|url| {
                page.site
                    .assets_for(&url)
                    .map(|assets| (assets, url.path().to_owned()))
            });
            page.resources
                .request(args, &environment, &method, asset, inbox.wake.clone())
        }))
    }

    pub(super) fn poll_resources(&self) {
        self.resources.poll();
    }

    pub(super) fn cancel_resources(&self) {
        self.resources.cancel();
    }

    fn message_handler(
        self: &Rc<Self>,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2WebMessageReceivedEventHandler {
        let page = Rc::clone(self);
        wv::WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
            let (Some(inbox), Some(sender), Some(args)) = (inbox.upgrade(), sender, args) else {
                return Ok(());
            };
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            let source = read_string(|value| unsafe { args.Source(value) })?;
            // SAFETY: `sender` is a live `ICoreWebView2` on this STA.
            let current = read_string(|value| unsafe { sender.Source(value) })?;
            if source != current || !Url::parse(&source).is_ok_and(|url| page.site.allows(&url)) {
                return Ok(());
            }
            let Some(json) = read_json_text(&args, MAX_PAGE_MESSAGE)? else {
                return Ok(());
            };
            let Ok(header) = serde_json::from_str::<MessageKind<'_>>(&json) else {
                return Ok(());
            };
            if header.kind.as_deref() == Some(SHORTCUT_KEY_KIND) {
                if let Ok(input) = serde_json::from_str::<ShortcutKey>(&json) {
                    handle_shortcut_input(input, Some(&sender), &inbox);
                }
                return Ok(());
            }
            if header.kind.as_deref() == Some(PRINTABLE_KEY_KIND) {
                if let Ok(input) = serde_json::from_str::<PrintableKey>(&json) {
                    page.on_printable_key(input, &sender, &inbox);
                }
                return Ok(());
            }
            if !page.bridged {
                return Ok(());
            }
            let Ok(event) = serde_json::from_str::<NativePageEvent>(&json) else {
                return Ok(());
            };
            let bytes = json.len();
            if page.has_room(bytes) {
                page.post(event, bytes, &inbox);
            } else if let NativePageEvent::Call { page_req, .. } = event {
                page.send_reply(&sender, &page_req, &Err("overloaded".into()))?;
            }
            Ok(())
        }))
    }

    fn on_printable_key(&self, input: PrintableKey, view: &ICoreWebView2, inbox: &Inbox) {
        if self.printable_nonce != input.nonce
            || !inbox.accepts_input(&input.input_lease)
            || !self.has_room(0)
        {
            return;
        }
        let Some(event) = self.forward_keys.borrow().printable(&input) else {
            return;
        };
        match inbox.resolve_shortcut(input.vk, input.repeat, || input.shortcut_modifiers()) {
            Shortcut::Leader(timeout) => arm_leader(view, inbox, timeout),
            Shortcut::Action(action) => inbox.post_shortcut(action, 1, input.repeat),
            Shortcut::Consumed => {}
            Shortcut::Pass => self.post(event, 0, inbox),
        }
    }

    pub(super) fn discard_input(&self) {
        self.events
            .borrow_mut()
            .retain(|event| !matches!(event, NativePageEvent::ForwardKey { .. }));
        self.forward_keys.borrow_mut().discard_pressed();
    }

    fn source_handler(
        self: &Rc<Self>,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2SourceChangedEventHandler {
        let page = Rc::clone(self);
        wv::SourceChangedEventHandler::create(Box::new(move |sender, _| {
            if let (Some(inbox), Some(sender)) = (inbox.upgrade(), sender) {
                // SAFETY: `sender` is a live `ICoreWebView2` on this STA.
                let url = read_string(|value| unsafe { sender.Source(value) })?;
                if Url::parse(&url).is_ok_and(|url| page.site.allows(&url))
                    && page.has_room(url.len())
                {
                    let size = url.len();
                    page.post(NativePageEvent::UrlChanged(url), size, &inbox);
                }
            }
            Ok(())
        }))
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

#[derive(Deserialize)]
struct MessageKind<'a> {
    #[serde(borrow)]
    kind: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShortcutKey {
    nonce: String,
    input_lease: String,
    leader_until: u64,
    #[serde(flatten)]
    chord: PrintableShortcut,
    repeat: bool,
}

pub(super) fn printable_script(inbox: &Inbox, page: Option<&ProtocolPage>) -> String {
    let nonce = page.map_or("", |page| page.printable_nonce.as_str());
    let rules = page.map_or_else(
        || json!({ "version": "0", "rules": [] }),
        |page| page.forward_keys.borrow().printable_rules(),
    );
    let shortcut_nonce = json!(inbox.shortcut_nonce);
    let capture = shortcut_capture(inbox);
    let nonce = json!(nonce);
    format!("({PRINTABLE_KEYS_SCRIPT})({nonce}, {rules}, {shortcut_nonce}, {capture});")
}

pub(super) fn handle_shortcut_json(
    json: &str,
    view: Option<&ICoreWebView2>,
    inbox: &Inbox,
) -> bool {
    let Ok(header) = serde_json::from_str::<MessageKind<'_>>(json) else {
        return false;
    };
    if header.kind.as_deref() != Some(SHORTCUT_KEY_KIND) {
        return false;
    }
    let Ok(input) = serde_json::from_str::<ShortcutKey>(json) else {
        return false;
    };
    handle_shortcut_input(input, view, inbox)
}

pub(super) fn handle_shortcut_message(
    frame: &Value,
    view: Option<&ICoreWebView2>,
    inbox: &Inbox,
) -> bool {
    if frame.get("kind").and_then(Value::as_str) != Some(SHORTCUT_KEY_KIND) {
        return false;
    }
    let Ok(input) = ShortcutKey::deserialize(frame) else {
        return false;
    };
    handle_shortcut_input(input, view, inbox)
}

fn handle_shortcut_input(input: ShortcutKey, view: Option<&ICoreWebView2>, inbox: &Inbox) -> bool {
    if input.nonce != inbox.shortcut_nonce {
        return false;
    }
    if !inbox.accepts_input(&input.input_lease) || input.chord.vk > 255 {
        return true;
    }
    if input.leader_until != 0 {
        if inbox.shortcut_leader_until.get() != input.leader_until
            || epoch_millis() >= input.leader_until
        {
            return true;
        }
        inbox.shortcut_leader_until.set(0);
        if let Some(view) = view {
            update_shortcut_capture(view, inbox);
        }
    } else if !inbox.modal_shortcuts.borrow().contains(&input.chord) {
        return true;
    }
    match inbox.resolve_shortcut(input.chord.vk, input.repeat, || KeyModifiers {
        shift: input.chord.shift,
        super_key: input.chord.super_key,
        ..KeyModifiers::default()
    }) {
        Shortcut::Leader(timeout) => {
            if let Some(view) = view {
                arm_leader(view, inbox, timeout);
            }
        }
        Shortcut::Action(action) => inbox.post_shortcut(action, 1, input.repeat),
        Shortcut::Consumed | Shortcut::Pass => {}
    }
    true
}

fn shortcut_capture(inbox: &Inbox) -> Value {
    json!({
        "inputLease": inbox.input_lease().map(|lease| lease.to_string()),
        "leaderUntil": inbox.shortcut_leader_until.get(),
        "keys": &*inbox.modal_shortcuts.borrow(),
    })
}

pub(super) fn update_shortcut_capture(view: &ICoreWebView2, inbox: &Inbox) {
    let capture = shortcut_capture(inbox);
    inbox
        .keyboard_frames
        .update(SHORTCUT_CAPTURE_CHANNEL, &capture);
    if let Err(error) = post_message(view, SHORTCUT_CAPTURE_CHANNEL, capture) {
        tracing::warn!("update WebView2 shortcut capture: {error}");
    }
}

fn arm_leader(view: &ICoreWebView2, inbox: &Inbox, timeout: Duration) {
    let duration = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    inbox
        .shortcut_leader_until
        .set(epoch_millis().saturating_add(duration));
    update_shortcut_capture(view, inbox);
}

fn epoch_millis() -> u64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn accelerator_handler(
    hwnd: HWND,
    inbox: Weak<Inbox>,
    page: Option<Rc<ProtocolPage>>,
) -> ICoreWebView2AcceleratorKeyPressedEventHandler {
    let mut captured = HashSet::new();
    let mut captured_lease = None;
    wv::AcceleratorKeyPressedEventHandler::create(Box::new(move |controller, args| {
        let (Some(inbox), Some(args)) = (inbox.upgrade(), args) else {
            return Ok(());
        };
        let lease = inbox.input_lease();
        if captured_lease != lease {
            captured.clear();
            captured_lease = lease;
        }
        if lease.is_none() {
            return Ok(());
        }
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        let mut vkey = 0;
        // SAFETY: `args` is a live COM event-args pointer on this STA.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            args.PhysicalKeyStatus(&mut status)?;
            args.VirtualKey(&mut vkey)?;
        }
        let identity = (vkey, status.ScanCode, status.IsExtendedKey.as_bool());
        match kind {
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_UP => {
                if captured.remove(&identity) {
                    // SAFETY: `args` is a live COM event-args pointer on this STA.
                    unsafe { args.SetHandled(true)? };
                    return Ok(());
                }
            }
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN => {
                let repeated = status.WasKeyDown.as_bool();
                if !repeated {
                    captured.remove(&identity);
                }
                let keys = keys::current_modifiers();
                let modifiers = KeyModifiers {
                    shift: keys.shift_key(),
                    ctrl: keys.control_key(),
                    alt: keys.alt_key() || status.IsMenuKeyDown.as_bool(),
                    super_key: keys.super_key(),
                    ..KeyModifiers::default()
                };
                let shortcut = inbox.resolve_shortcut(vkey as u16, repeated, || modifiers);
                let close = matches!(shortcut, Shortcut::Pass)
                    && is_window_close_chord(vkey as u16, modifiers);
                if close || !matches!(shortcut, Shortcut::Pass) || captured.contains(&identity) {
                    // SAFETY: `args` is a live COM event-args pointer on this STA.
                    unsafe { args.SetHandled(true)? };
                    captured.insert(identity);
                    if let Shortcut::Leader(timeout) = shortcut {
                        if let Some(controller) = controller {
                            // SAFETY: `controller` is a live WebView2 controller on this STA.
                            let view = unsafe { controller.CoreWebView2()? };
                            arm_leader(&view, &inbox, timeout);
                        }
                        return Ok(());
                    }
                    let modifier = matches!(vkey, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5);
                    if !repeated
                        && !modifier
                        && inbox.shortcut_leader_until.replace(0) != 0
                        && let Some(controller) = controller
                    {
                        // SAFETY: `controller` is a live WebView2 controller on this STA.
                        let view = unsafe { controller.CoreWebView2()? };
                        update_shortcut_capture(&view, &inbox);
                    }
                    if let Shortcut::Action(action) = shortcut {
                        let repeats = status.RepeatCount.clamp(1, u32::from(u16::MAX)) as u16;
                        inbox.post_shortcut(action, repeats, repeated);
                    } else if close
                        && !repeated
                        // SAFETY: `hwnd.0` is the live window handle and `WM_CLOSE` carries no pointers.
                        && unsafe { PostMessageW(hwnd.0, WM_CLOSE, 0, 0) } == 0
                    {
                        return Err(windows::core::Error::from_thread());
                    }
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        if let Some(page) = &page
            && page.has_room(0)
            && let Some(event) = page
                .forward_keys
                .borrow_mut()
                .handle(&args, kind, status, vkey)?
        {
            page.post(event, 0, &inbox);
        }
        Ok(())
    }))
}

fn post_message(view: &ICoreWebView2, channel: &str, frame: Value) -> windows::core::Result<()> {
    let message = json!({ "channel": channel, "frame": frame }).to_string();
    // SAFETY: `view` is a live `ICoreWebView2` on this STA.
    unsafe { view.PostWebMessageAsJson(&HSTRING::from(message)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_scheme_is_scoped_to_one_registration() -> Result<()> {
        let source = Arc::new(AssetSource::Inline(Arc::new(b"only a".to_vec())));
        let site = Site::Local {
            handle: "handle-a".into(),
            assets: source.clone(),
        };
        let local = Url::parse("orzma://handle-a/index.html")?;
        assert!(Arc::ptr_eq(&site.assets_for(&local).unwrap(), &source));
        for uri in [
            "orzma://handle-b/index.html",
            "orzma://other@handle-a/index.html",
            "orzma://handle-a:80/index.html",
            "file:///index.html",
            "https://handle-a/index.html",
        ] {
            let url = Url::parse(uri)?;
            assert!(!site.allows(&url), "{uri}");
            assert!(site.assets_for(&url).is_none(), "{uri}");
        }
        assert!(Site::Remote.assets_for(&local).is_none());
        Ok(())
    }

    #[test]
    fn preload_scripts_share_lexical_scope_and_only_run_in_the_top_frame() -> Result<()> {
        let preload = top_frame_preload(&[
            "const first = window.orzma.value; window.steps = [first];".into(),
            "let second = first + 1; window.steps.push(second);".into(),
        ]);
        let runtime = rquickjs::Runtime::new()?;
        let context = rquickjs::Context::full(&runtime)?;
        context.with(|context| -> rquickjs::Result<()> {
            context.eval::<(), _>(
                "globalThis.window = { orzma: { value: 41 } }; window.top = window;",
            )?;
            context.eval::<(), _>(preload.as_str())?;
            assert_eq!(
                context.eval::<String, _>("JSON.stringify(window.steps)")?,
                "[41,42]"
            );

            context.eval::<(), _>("globalThis.window = { top: {} };")?;
            context.eval::<(), _>(preload.as_str())?;
            assert!(context.eval::<bool, _>("window.steps === undefined")?);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn printable_shortcuts_require_the_controller_nonce_and_current_capture() {
        let calls = Rc::new(Cell::new(0));
        let observer = Rc::clone(&calls);
        let inbox = Inbox {
            next: Cell::default(),
            focus_events: RefCell::default(),
            form: None,
            shortcuts: RefCell::new(Some(Rc::new(move |_, modifiers, _| {
                assert!(modifiers.shift && modifiers.super_key);
                observer.set(observer.get() + 1);
                (Shortcut::Consumed, None)
            }))),
            shortcut_actions: RefCell::default(),
            shortcut_nonce: "this-controller".into(),
            keyboard_frames: KeyboardFrames::default(),
            input_focus: Cell::new(super::super::InputFocus {
                owned: true,
                native: true,
                generation: 1,
            }),
            shortcut_leader_until: Cell::default(),
            modal_shortcuts: RefCell::new(vec![PrintableShortcut {
                vk: u16::from(b'G'),
                shift: true,
                super_key: true,
            }]),
            wake: Arc::new(|| {}),
        };
        let frame = |nonce, vk: u8, leader_until: u64, input_lease: &str| {
            json!({
                "kind": SHORTCUT_KEY_KIND, "nonce": nonce, "vk": vk,
                "leaderUntil": leader_until, "shift": true, "superKey": true, "repeat": false,
                "inputLease": input_lease,
            })
        };
        let handle = |value: Value| handle_shortcut_json(&value.to_string(), None, &inbox);
        assert!(!handle(frame("other", b'G', 0, "1")));
        assert!(!handle(
            json!({ "kind": SHORTCUT_KEY_KIND, "value": "form text" })
        ));
        assert!(handle(frame("this-controller", b'U', 0, "1")));
        let mut without_super = frame("this-controller", b'G', 0, "1");
        without_super["superKey"] = false.into();
        assert!(handle(without_super));
        assert_eq!(calls.get(), 0);
        assert!(handle(frame("this-controller", b'G', 0, "1")));
        let deadline = epoch_millis() + 10_000;
        inbox.shortcut_leader_until.set(deadline);
        assert!(handle(frame("this-controller", b'U', deadline, "1")));
        assert_eq!(inbox.shortcut_leader_until.get(), 0);
        assert!(handle(frame("this-controller", b'U', deadline, "1")));
        assert_eq!(calls.get(), 2);

        inbox.update_input_focus(|focus| focus.owned = false, None);
        assert!(handle(frame("this-controller", b'G', 0, "1")));
        inbox.update_input_focus(|focus| focus.owned = true, None);
        assert!(handle(frame("this-controller", b'G', 0, "1")));
        assert_eq!(calls.get(), 2);
        assert!(handle(frame("this-controller", b'G', 0, "2")));
        assert_eq!(calls.get(), 3);
        let escaped = frame("this-controller", b'G', 0, "2")
            .to_string()
            .replace("laztty.", "laztty\\u002e");
        assert!(handle_shortcut_json(&escaped, None, &inbox));
        assert_eq!(calls.get(), 4);
        assert!(handle_shortcut_message(
            &frame("this-controller", b'G', 0, "2"),
            None,
            &inbox
        ));
        assert_eq!(calls.get(), 5);
    }
}
