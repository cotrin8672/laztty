//! Printable-key preload script, shortcut capture synchronization, and accelerator handling.
use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use laztty_terminal_api::KeyModifiers;
use serde::Deserialize;
use serde_json::{Value, json};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
};

use super::{Inbox, ProtocolPage, keys, post_message};
use crate::{
    config::{PrintableShortcut, Shortcut},
    keyboard::is_window_close_chord,
};

const PRINTABLE_KEYS_SCRIPT: &str = include_str!("printable_keys.js");
pub(super) const PRINTABLE_KEYS_CHANNEL: &str = "laztty.printable-keys";
pub(super) const PRINTABLE_KEY_KIND: &str = "laztty.printable-key";
const SHORTCUT_CAPTURE_CHANNEL: &str = "laztty.shortcut-capture";
pub(super) const SHORTCUT_KEY_KIND: &str = "laztty.shortcut-key";

#[derive(Deserialize)]
pub(super) struct MessageKind<'a> {
    #[serde(borrow)]
    pub(super) kind: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShortcutKey {
    nonce: String,
    input_lease: String,
    leader_until: u64,
    #[serde(flatten)]
    chord: PrintableShortcut,
    repeat: bool,
}

pub(in crate::webview) fn printable_script(inbox: &Inbox, page: Option<&ProtocolPage>) -> String {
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

pub(in crate::webview) fn handle_shortcut_message(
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

pub(super) fn handle_shortcut_input(
    input: ShortcutKey,
    view: Option<&ICoreWebView2>,
    inbox: &Inbox,
) -> bool {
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

pub(super) fn shortcut_capture(inbox: &Inbox) -> Value {
    json!({
        "inputLease": inbox.input_lease().map(|lease| lease.to_string()),
        "leaderUntil": inbox.shortcut_leader_until.get(),
        "keys": &*inbox.modal_shortcuts.borrow(),
    })
}

pub(in crate::webview) fn update_shortcut_capture(view: &ICoreWebView2, inbox: &Inbox) {
    let capture = shortcut_capture(inbox);
    inbox
        .keyboard_frames
        .update(SHORTCUT_CAPTURE_CHANNEL, &capture);
    if let Err(error) = post_message(view, SHORTCUT_CAPTURE_CHANNEL, capture) {
        tracing::warn!("update WebView2 shortcut capture: {error}");
    }
}

pub(super) fn arm_leader(view: &ICoreWebView2, inbox: &Inbox, timeout: Duration) {
    let duration = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    inbox
        .shortcut_leader_until
        .set(epoch_millis().saturating_add(duration));
    update_shortcut_capture(view, inbox);
}

pub(super) fn epoch_millis() -> u64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

pub(in crate::webview) fn accelerator_handler(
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
                        // SAFETY: `hwnd` is the live window handle and `WM_CLOSE` carries no pointers.
                        && let Err(error) = unsafe {
                            PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
                        }
                    {
                        return Err(error);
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
