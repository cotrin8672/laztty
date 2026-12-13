use super::{super::Input, capture::call};
use crate::webview::WebView;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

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
