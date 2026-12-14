use super::{super::Input, capture::call};
use crate::webview::WebView;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

// The server can blur a page after its pane has left the client's layout.
// Unwind only inputs received by this document, including on a socket blur.
#[derive(Default)]
pub(super) struct Held {
    buttons: u32,
    preedit: bool,
}

impl Held {
    pub(super) fn deliver(
        &mut self,
        input: Input,
        mut send: impl FnMut(Input) -> Result<()>,
    ) -> Result<()> {
        match &input {
            Input::Focus(false) => {
                // A rejected mouse event must not prevent the remaining
                // releases, IME cancellation, or loss of focus.
                let held = std::mem::take(self);
                let mut result = Ok(());
                if held.buttons != 0 {
                    for release in Input::release_buttons(held.buttons) {
                        result = result.and(send(release));
                    }
                    result = result.and(send(Input::leave()));
                }
                if held.preedit {
                    result = result.and(send(Input::Preedit(String::new())));
                }
                return result.and(send(input));
            }
            Input::Mouse { kind, .. } => {
                for (mask, down, up) in Input::button_messages() {
                    if *kind == down {
                        self.buttons |= mask;
                    } else if *kind == up {
                        self.buttons &= !mask;
                    }
                }
            }
            Input::Preedit(text) => self.preedit = !text.is_empty(),
            Input::Commit(_) => self.preedit = false,
            _ => {}
        }
        send(input)
    }
}

fn key_name(vk: u32) -> &'static str {
    match vk {
        8 => "Backspace",
        9 => "Tab",
        13 => "Enter",
        16 => "Shift",
        17 => "Control",
        18 => "Alt",
        27 => "Escape",
        32 => " ",
        33 => "PageUp",
        34 => "PageDown",
        35 => "End",
        36 => "Home",
        37 => "ArrowLeft",
        38 => "ArrowUp",
        39 => "ArrowRight",
        40 => "ArrowDown",
        45 => "Insert",
        46 => "Delete",
        _ => "",
    }
}
fn key_params(down: bool, vk: u32, modifiers: u8, text: String) -> Value {
    let key = if key_name(vk).is_empty() {
        if text.is_empty() && (48..=90).contains(&vk) {
            (vk as u8 as char).to_ascii_lowercase().to_string()
        } else {
            text.clone()
        }
    } else {
        key_name(vk).to_owned()
    };
    let kind = if !down {
        "keyUp"
    } else if text.is_empty() {
        "rawKeyDown"
    } else {
        "keyDown"
    };
    json!({"type":kind,"key":key,"modifiers":modifiers,"windowsVirtualKeyCode":vk,"nativeVirtualKeyCode":vk,"text":if down{text}else{String::new()}})
}

pub(super) fn deliver(view: &WebView, input: Input) -> Result<()> {
    let Some(core) = view.core() else {
        return Ok(());
    };
    let (method, params) = match input {
        Input::Cancel => return Ok(()),
        Input::Mouse {
            kind,
            keys,
            data,
            x,
            y,
        } => {
            ensure!(
                (0x200..=0x20e).contains(&kind) || kind == 0x2a3,
                "invalid WebView2 mouse event"
            );
            return view.mouse(kind, keys, data, x, y);
        }
        Input::Focus(focused) => {
            view.set_input_focus(focused);
            // A mouse press can give the controller native focus as well as
            // emulated focus. Don't leave that focus on a hidden document.
            if !focused && view.has_native_focus() {
                // SAFETY: The WebView2 host owns this STA's input queue.
                // NULL releases focus without activating another window.
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(std::ptr::null_mut());
                }
            }
            (
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled":focused}),
            )
        }
        Input::Key {
            down,
            vk,
            modifiers,
            text,
        } => {
            ensure!(vk <= 255 && modifiers <= 15, "invalid WebView2 key");
            (
                "Input.dispatchKeyEvent",
                key_params(down, vk, modifiers, text),
            )
        }
        Input::Commit(text) => ("Input.insertText", json!({"text":text})),
        Input::Preedit(text) => {
            let at = text.encode_utf16().count();
            (
                "Input.imeSetComposition",
                json!({"text":text,"selectionStart":at,"selectionEnd":at}),
            )
        }
    };
    call(core, method, params, |_| {})
}

#[test]
fn blur_releases_only_outstanding_input_before_losing_focus() {
    use windows_sys::Win32::UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP},
    };
    let mut held = Held::default();
    let mouse = |kind, keys| Input::Mouse {
        kind,
        keys,
        data: 0,
        x: 2,
        y: 3,
    };
    for input in [
        mouse(WM_LBUTTONDOWN, 1),
        mouse(WM_RBUTTONDOWN, 3),
        Input::Preedit("に".into()),
    ] {
        held.deliver(input, |_| Ok(())).unwrap();
    }
    let blur = |held: &mut Held| {
        let mut events = Vec::new();
        held.deliver(Input::Focus(false), |input| {
            events.push(input);
            Ok(())
        })
        .unwrap();
        events
    };
    assert!(matches!(blur(&mut held).as_slice(), [
        Input::Mouse { kind: WM_LBUTTONUP, keys: 2, x: -1, y: -1, .. },
        Input::Mouse { kind: WM_RBUTTONUP, keys: 0, x: -1, y: -1, .. },
        Input::Mouse { kind: WM_MOUSELEAVE, .. },
        Input::Preedit(text), Input::Focus(false)
    ] if text.is_empty()));
    assert!(matches!(blur(&mut held).as_slice(), [Input::Focus(false)]));
    for input in [
        mouse(WM_LBUTTONDOWN, 1),
        mouse(WM_LBUTTONUP, 0),
        Input::Preedit("に".into()),
        Input::Commit("二".into()),
    ] {
        held.deliver(input, |_| Ok(())).unwrap();
    }
    assert!(matches!(blur(&mut held).as_slice(), [Input::Focus(false)]));
}

#[test]
fn a_failed_button_release_does_not_keep_composition_or_focus() {
    let mut held = Held {
        buttons: 1,
        preedit: true,
    };
    let mut events = Vec::new();
    let error = held
        .deliver(Input::Focus(false), |input| {
            events.push(input);
            ensure!(events.len() > 1, "button release failed");
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "button release failed");
    assert!(matches!(
        events.as_slice(),
        [Input::Mouse { .. }, Input::Mouse { .. }, Input::Preedit(text), Input::Focus(false)]
        if text.is_empty()
    ));
    assert_eq!(held.buttons, 0);
    assert!(!held.preedit);
}
