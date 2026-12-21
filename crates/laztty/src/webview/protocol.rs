//! A private offline environment renders each terminal-owned page. Its only
//! resource is its initial document; no page messages are accepted.
mod assets;
mod frames;
mod handlers;
mod shortcuts;

use self::assets::ResourceResponses;
use super::{Inbox, Step, configure_page_settings};
use anyhow::{Context, Result, ensure};
pub(super) use frames::KeyboardFrames;
use serde_json::{Value, json};
pub(super) use shortcuts::{
    accelerator_handler, handle_shortcut_message, printable_script, update_shortcut_capture,
};
use shortcuts::{handle_shortcut_json, shortcut_capture};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use url::Url;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::Foundation::E_POINTER,
    core::{HSTRING, Interface},
};

pub(super) struct ProtocolPage {
    offline_navigation_started: Cell<bool>,
    url: Url,
    resources: ResourceResponses,
    requests: RefCell<Vec<u64>>,
    document_available: Cell<bool>,
    navigation_id: Cell<Option<u64>>,
    error_page: Cell<bool>,
}

impl ProtocolPage {
    pub(super) fn new(surface: &crate::session_wire::Surface) -> Result<Self> {
        let handle = &surface.spec.handle;
        let id = handle.strip_prefix("apc-").unwrap_or_default();
        ensure!(
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid offline APC document identifier"
        );
        let url = Url::parse(&surface.spec.entry()).context("parse the offline page URL")?;
        Ok(Self {
            offline_navigation_started: Cell::default(),
            url,
            resources: ResourceResponses::default(),
            requests: RefCell::default(),
            document_available: Cell::default(),
            navigation_id: Cell::default(),
            error_page: Cell::default(),
        })
    }

    pub(super) fn entry(&self) -> &Url {
        &self.url
    }

    pub(super) fn document_available(&self) -> bool {
        self.document_available.get()
    }

    pub(super) fn drain_requests(&self) -> Vec<u64> {
        self.requests.take()
    }

    pub(super) fn start_navigation(&self, view: &ICoreWebView2) -> windows::core::Result<()> {
        // SAFETY: this STA owns the view; only the unique document URL can navigate.
        unsafe { view.Navigate(&HSTRING::from(self.url.as_str())) }
    }

    pub(super) fn environment_options() -> ICoreWebView2EnvironmentOptions {
        let scheme = wv::CoreWebView2CustomSchemeRegistration::new("orzma".into());
        let options = wv::CoreWebView2EnvironmentOptions::default();
        // SAFETY: scheme and options are uniquely owned before handing them to WebView2.
        unsafe {
            options.set_exclusive_user_data_folder_access(true);
            scheme.set_treat_as_secure(true);
            scheme.set_has_authority_component(true);
            options.set_scheme_registrations(vec![Some(scheme.into())]);
        }
        options.into()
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
            // SAFETY: args is live on this STA.
            unsafe { args.ok_or(E_POINTER)?.SetHandled(true) }
        }));
        let permission = wv::PermissionRequestedEventHandler::create(Box::new(|_, args| {
            // SAFETY: args is live on this STA.
            unsafe {
                args.ok_or(E_POINTER)?
                    .SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            }
        }));
        let content_loading = self.content_loading();
        let completion = self.navigation_completion(Rc::downgrade(inbox));
        let resource = self.resource_handler(environment.clone(), Rc::downgrade(inbox));
        let mut token = 0;
        configure_page_settings(view, false)?;
        super::offline::restrict(view)?;
        // SAFETY: the view and handlers are live on this STA. An older runtime
        // missing the all-source filter fails closed before initial navigation.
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
            view.cast::<ICoreWebView2_22>()?
                .AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &HSTRING::from("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?;
        }
        Ok(())
    }
}

fn post_message(view: &ICoreWebView2, channel: &str, frame: Value) -> windows::core::Result<()> {
    let message = json!({ "channel": channel, "frame": frame }).to_string();
    // SAFETY: view is live on this STA. Used by trusted local configuration pages only.
    unsafe { view.PostWebMessageAsJson(&HSTRING::from(message)) }
}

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

#[cfg(test)]
mod tests;
