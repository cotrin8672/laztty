//! Accelerator key handling for WebView2 surfaces.
use std::collections::HashSet;
use std::rc::Weak;

use laztty_terminal_api::KeyModifiers;
use rune_window::keyboard::ModifiersState;
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::Input::KeyboardAndMouse::{
        GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    },
    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
};

use super::Inbox;
use crate::{config::Shortcut, keyboard::is_window_close_chord};

pub(in crate::webview) fn accelerator_handler(
    hwnd: HWND,
    inbox: Weak<Inbox>,
) -> ICoreWebView2AcceleratorKeyPressedEventHandler {
    let mut captured = HashSet::new();
    let mut captured_lease = None;
    wv::AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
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
                let keys = current_modifiers();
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
        Ok(())
    }))
}

fn current_modifiers() -> ModifiersState {
    let pressed = |key: VIRTUAL_KEY| {
        // SAFETY: `GetKeyState` takes only a virtual-key value.
        unsafe { GetKeyState(i32::from(key.0)) < 0 }
    };
    let mut modifiers = ModifiersState::empty();
    modifiers.set(ModifiersState::CONTROL, pressed(VK_CONTROL));
    modifiers.set(ModifiersState::ALT, pressed(VK_MENU));
    modifiers.set(ModifiersState::SHIFT, pressed(VK_SHIFT));
    modifiers.set(ModifiersState::SUPER, pressed(VK_LWIN) || pressed(VK_RWIN));
    modifiers
}
