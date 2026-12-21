//! Navigation and single-document asset interception for offline APC pages.
use super::{Inbox, ProtocolPage, Step};
use crate::webview::{messages::read_string, read_navigation_status};
use std::rc::{Rc, Weak};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{Win32::Foundation::E_POINTER, core::BOOL};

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
            let allowed = super::allow_offline_navigation(
                &page.url,
                &page.offline_navigation_started,
                top_document,
                &uri,
            );
            if !allowed {
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.SetCancel(true)? };
            } else if top_document {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                page.navigation_id.set(Some(id));
                page.error_page.set(false);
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
        wv::DOMContentLoadedEventHandler::create(Box::new(move |_, args| {
            if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                if page.navigation_id.get() == Some(id) && !page.error_page.get() {
                    page.document_available.set(true);
                    (inbox.wake)();
                }
            }
            Ok(())
        }))
    }

    pub(super) fn navigation_completion(
        self: &Rc<Self>,
        inbox: Weak<Inbox>,
    ) -> ICoreWebView2NavigationCompletedEventHandler {
        let page = Rc::clone(self);
        wv::NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                let mut id = 0;
                // SAFETY: `args` is a live COM event-args pointer on this STA.
                unsafe { args.NavigationId(&mut id)? };
                if page.navigation_id.get() == Some(id) {
                    page.navigation_id.set(None);
                    let status = read_navigation_status(&args);
                    tracing::debug!(
                        target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                        ?status, "Offline WebView2 navigation completed"
                    );
                    if matches!(status, Ok(None)) {
                        page.document_available.set(true);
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
}
