//! WebView2 COM event handlers for focus and navigation completion.
use std::rc::{Rc, Weak};

use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::Foundation::{E_POINTER, HWND},
    core::BOOL,
};

use super::{FocusEvent, Inbox, protocol};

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

pub(super) fn configure_focus(
    hwnd: HWND,
    controller: &ICoreWebView2Controller,
    inbox: &Rc<Inbox>,
) -> windows::core::Result<()> {
    let inbox = Rc::downgrade(inbox);
    let key_input = protocol::accelerator_handler(hwnd, inbox.clone());
    let got_focus = focus_handler(inbox.clone(), FocusEvent::GotFocus);
    let lost_focus = focus_handler(inbox.clone(), FocusEvent::LostFocus);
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

fn focus_handler(inbox: Weak<Inbox>, event: FocusEvent) -> ICoreWebView2FocusChangedEventHandler {
    wv::FocusChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(inbox) = inbox.upgrade() {
            inbox.update_input_focus(|focus| focus.native = matches!(event, FocusEvent::GotFocus));
            inbox.post_focus(event);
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
