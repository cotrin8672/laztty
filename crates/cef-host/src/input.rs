//! CEF-specific event encoding. Placement and shortcut decisions stay in the client.
use cef::{
    BrowserHost, ImplBrowserHost, KeyEvent, KeyEventType, MouseButtonType, MouseEvent,
    sys::cef_event_flags_t as Flag,
};
use laztty_webview_protocol::{
    Input,
    input::{Button, Key, Modifiers, Pointer},
};

fn flag(enabled: bool, mask: Flag) -> u32 {
    if enabled { mask.0.cast_unsigned() } else { 0 }
}

fn flags(mods: Modifiers) -> u32 {
    flag(mods.control, Flag::CEF_EVENTFLAG_CONTROL_DOWN)
        | flag(mods.shift, Flag::CEF_EVENTFLAG_SHIFT_DOWN)
        | flag(mods.alt, Flag::CEF_EVENTFLAG_ALT_DOWN)
        | flag(mods.meta, Flag::CEF_EVENTFLAG_COMMAND_DOWN)
}

pub(crate) fn send(host: &BrowserHost, input: Input) {
    match input {
        Input::Pointer {
            x,
            y,
            event,
            modifiers,
            left,
            middle,
            right,
        } => {
            let mouse = MouseEvent {
                x,
                y,
                modifiers: flags(modifiers)
                    | flag(left, Flag::CEF_EVENTFLAG_LEFT_MOUSE_BUTTON)
                    | flag(middle, Flag::CEF_EVENTFLAG_MIDDLE_MOUSE_BUTTON)
                    | flag(right, Flag::CEF_EVENTFLAG_RIGHT_MOUSE_BUTTON),
            };
            match event {
                Pointer::Move | Pointer::Leave => {
                    host.send_mouse_move_event(Some(&mouse), i32::from(event == Pointer::Leave));
                }
                Pointer::Wheel { x, y } => host.send_mouse_wheel_event(Some(&mouse), x, y),
                Pointer::Button { button, down } => {
                    let button = match button {
                        Button::Left => MouseButtonType::LEFT,
                        Button::Middle => MouseButtonType::MIDDLE,
                        Button::Right => MouseButtonType::RIGHT,
                    };
                    host.send_mouse_click_event(Some(&mouse), button, i32::from(!down), 1);
                }
            }
        }
        Input::Key {
            event,
            code,
            scan,
            modifiers,
        } => {
            host.send_key_event(Some(&key_event(event, code, scan, modifiers)));
        }
    }
}

fn key_event(event: Key, code: u16, scan: u32, modifiers: Modifiers) -> KeyEvent {
    let repeated = matches!(event, Key::Down { repeat: true });
    let character = if event == Key::Character { code } else { 0 };
    KeyEvent {
        type_: match event {
            Key::Down { .. } => KeyEventType::RAWKEYDOWN,
            Key::Up => KeyEventType::KEYUP,
            Key::Character => KeyEventType::CHAR,
        },
        modifiers: flags(modifiers) | flag(repeated, Flag::CEF_EVENTFLAG_IS_REPEAT),
        windows_key_code: i32::from(code),
        native_key_code: native_code(scan, event == Key::Up, repeated, modifiers.alt),
        is_system_key: i32::from(modifiers.alt && !modifiers.control),
        character,
        unmodified_character: character,
        ..Default::default()
    }
}

#[cfg(windows)]
fn native_code(scan: u32, up: bool, repeated: bool, alt: bool) -> i32 {
    // Win32 LPARAM contains the scan byte, extended flag, Alt context,
    // previous state and transition. Each repeated event is sent separately.
    (1 | ((scan & 0xff) << 16)
        | (u32::from(scan & 0xff00 == 0xe000) << 24)
        | (u32::from(alt) << 29)
        | (u32::from(up || repeated) << 30)
        | (u32::from(up) << 31))
        .cast_signed()
}

#[cfg(not(windows))]
fn native_code(scan: u32, _: bool, _: bool, _: bool) -> i32 {
    scan.cast_signed()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn extended_key_up_and_repeat_keep_their_native_state() {
        let mods = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let key = key_event(Key::Up, 0x25, 0xe04b, mods);
        assert_eq!(key.native_key_code.cast_unsigned(), 0xc14b0001);
        assert_eq!(
            key.modifiers,
            Flag::CEF_EVENTFLAG_SHIFT_DOWN.0.cast_unsigned()
        );
        assert_eq!(native_code(0x1e, false, true, false), 0x401e0001);
    }
}
