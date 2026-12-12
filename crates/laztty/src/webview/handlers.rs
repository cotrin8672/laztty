//! WebView2 COM event handlers for local pages, focus, and navigation completion.
use std::rc::{Rc, Weak};

use url::{Origin, Url};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::Foundation::{E_POINTER, HWND},
    core::{BOOL, HSTRING, Interface},
};

use super::{
    FocusEvent, Inbox, Page, Step, allows_local_page,
    messages::{read_form_submission, read_string},
    protocol::{self, ProtocolPage},
};

pub(super) fn configure_page_settings(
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

pub(super) fn configure_local_page(
    view: &ICoreWebView2,
    page: &Page,
    entry_url: &Url,
    inbox: &Rc<Inbox>,
) -> windows::core::Result<()> {
    let local_origin = entry_url.origin();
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
    let completion = navigation_completion(Rc::downgrade(inbox));
    let mut token = 0;
    let view3: ICoreWebView2_3 = view.cast()?;
    configure_page_settings(view, true)?;
    // SAFETY: `view` and all handlers are live COM objects on this STA.
    unsafe {
        view.add_NavigationStarting(&navigation, &mut token)?;
        view.add_FrameNavigationStarting(&navigation, &mut token)?;
        view.add_NewWindowRequested(&popups, &mut token)?;
        view.add_NavigationCompleted(&completion, &mut token)?;
        let submission = form_submission_handler(Rc::downgrade(inbox), local_origin);
        view.add_WebMessageReceived(&submission, &mut token)?;
        view3.SetVirtualHostNameToFolderMapping(
            &HSTRING::from(entry_url.host_str().ok_or(E_POINTER)?),
            &HSTRING::from(page.directory()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
        )?;
    }
    Ok(())
}

pub(super) fn configure_focus(
    hwnd: HWND,
    controller: &ICoreWebView2Controller,
    inbox: &Rc<Inbox>,
    protocol: Option<Rc<ProtocolPage>>,
) -> windows::core::Result<()> {
    let inbox = Rc::downgrade(inbox);
    let key_input = protocol::accelerator_handler(hwnd, inbox.clone(), protocol.clone());
    let got_focus = focus_handler(inbox.clone(), protocol.clone(), FocusEvent::GotFocus);
    let lost_focus = focus_handler(inbox.clone(), protocol, FocusEvent::LostFocus);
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

pub(super) fn read_navigation_status(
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
