//! WebView2 COM event handlers for Orzma protocol pages (navigation, resources, messages, source).
use std::rc::{Rc, Weak};

use url::Url;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{Win32::Foundation::E_POINTER, core::BOOL};

use super::{
    Inbox, MAX_PAGE_MESSAGE, NativePageEvent, PRINTABLE_KEY_KIND, ProtocolPage, SHORTCUT_KEY_KIND,
    Step,
    keys::PrintableKey,
    shortcuts::{
        MessageKind, ShortcutKey, arm_leader, handle_shortcut_input, update_shortcut_capture,
    },
};
use crate::{
    config::Shortcut,
    webview::{
        messages::{read_json_text, read_string},
        read_navigation_status,
    },
};

impl ProtocolPage {
    pub(super) fn navigation_handler(
        self: &Rc<Self>,
        top_document: bool,
    ) -> ICoreWebView2NavigationStartingEventHandler {
        let page = Rc::clone(self);
        wv::NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            let uri = read_string(|value| unsafe { args.Uri(value) })?;
            let allowed = if page.offline {
                super::allow_offline_navigation(
                    &page.url,
                    &page.offline_navigation_started,
                    top_document,
                    &uri,
                )
            } else {
                Url::parse(&uri).is_ok_and(|url| page.site.allows(&url))
            };
            if !allowed {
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

    pub(super) fn content_loading(self: &Rc<Self>) -> ICoreWebView2ContentLoadingEventHandler {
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

    pub(super) fn dom_loaded(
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

    pub(super) fn navigation_completion(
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
                    if page.offline {
                        tracing::debug!(
                            target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                            ?status, "Offline WebView2 navigation completed"
                        );
                    }
                    if matches!(status, Ok(None)) {
                        page.document_loaded(sender.as_ref(), &inbox);
                    }
                    inbox.post(Step::Navigation(status));
                }
            }
            Ok(())
        }))
    }

    pub(super) fn resource_handler(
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
            page.request_asset(args, &environment, &method, uri, &inbox)
        }))
    }

    pub(super) fn message_handler(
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

    pub(super) fn on_printable_key(
        &self,
        input: PrintableKey,
        view: &ICoreWebView2,
        inbox: &Inbox,
    ) {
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

    pub(super) fn source_handler(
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
}
