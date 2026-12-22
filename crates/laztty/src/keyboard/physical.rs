use laztty_terminal_api::{Key, KeyModifiers, Modifiers, PhysicalKey};
use rune_window::{
    event::KeyEvent,
    keyboard::{Key as RuneKey, KeyCode, NamedKey, PhysicalKey as RunePhysicalKey},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Rune derives a physical key from the VK when a synthetic alphanumeric keydown
/// carries a conflicting scan. Match that key, not the raw message's scan.
pub(crate) fn message_scancode(vk: u16, lparam: isize) -> Option<u32> {
    use rune_window::platform::scancode::PhysicalKeyExtScancode;

    // Rune represents a Unicode packet as an unidentified key, not a press
    // that could consume a marker, regardless of its scan bits.
    if vk == VK_PACKET {
        return None;
    }
    let raw = ((lparam.cast_unsigned() >> 16) & 0xff) as u32;
    let extended = lparam & (1 << 24) != 0;
    let scan = raw | if extended { 0xe000 } else { 0 };
    // SAFETY: Both mappings use scalar values and the calling GUI thread's keyboard layout.
    let map = |key, mode| unsafe { MapVirtualKeyW(key, mode) };
    let vk = u32::from(vk);
    let alphanumeric = matches!(vk, 0x30..=0x39 | 0x41..=0x5a);
    let scan = if raw == 0 || (alphanumeric && map(scan, MAPVK_VSC_TO_VK_EX) != vk) {
        match map(vk, MAPVK_VK_TO_VSC_EX) {
            0 if raw != 0 => scan,
            mapped => mapped,
        }
    } else {
        scan
    };
    match RunePhysicalKey::from_scancode(scan) {
        RunePhysicalKey::Code(code) => code.to_scancode(),
        RunePhysicalKey::Unidentified(_) => None,
    }
}

pub(crate) fn key_modifiers() -> KeyModifiers {
    // Rune window's Windows modifier event omits lock states and modifier sides.
    let mut state = [0; 256];
    // SAFETY: `state` is a 256-byte writable buffer as required by `GetKeyboardState`.
    unsafe { GetKeyboardState(state.as_mut_ptr()) };
    let pressed = |key| state[usize::from(key)] & 0x80 != 0;
    let locked = |key| state[usize::from(key)] & 1 != 0;
    KeyModifiers {
        shift: pressed(VK_SHIFT),
        alt: pressed(VK_MENU),
        ctrl: pressed(VK_CONTROL),
        super_key: pressed(VK_LWIN) || pressed(VK_RWIN),
        caps_lock: locked(VK_CAPITAL),
        num_lock: locked(VK_NUMLOCK),
        right_shift: pressed(VK_RSHIFT),
        right_alt: pressed(VK_RMENU),
        right_ctrl: pressed(VK_RCONTROL),
        right_super: pressed(VK_RWIN),
    }
}

pub(crate) fn filter_alt_graph(mut native: KeyModifiers, modifiers: Modifiers) -> KeyModifiers {
    // Windows represents AltGr as Ctrl+Alt. Rune window filters that pair using
    // its layout data before it reports aggregate modifier state.
    if native.right_alt && !modifiers.ctrl && !modifiers.alt {
        native.ctrl = false;
        native.alt = false;
        native.right_ctrl = false;
        native.right_alt = false;
    }
    native
}

pub(crate) fn key_text<'a>(event: &'a KeyEvent, late_text: Option<&'a str>) -> Option<&'a str> {
    // A late CHAR belongs to this scan even if rune-window attached another
    // scan's text to the key event. Controls are encoded from key and mods.
    let printable = |text: &&str| !text.is_empty() && !text.chars().any(char::is_control);
    if let Some(text) = late_text {
        return Some(text).filter(printable);
    }
    event.text.as_deref().filter(printable).or_else(|| {
        if let RuneKey::Character(text) = &event.logical_key {
            Some(text.as_str()).filter(printable)
        } else {
            None
        }
    })
}

pub(crate) fn single_printable(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let character = chars.next()?;
    (chars.next().is_none() && !character.is_control()).then_some(character)
}

pub(crate) fn physical_key(physical: RunePhysicalKey, logical: &RuneKey) -> PhysicalKey {
    use KeyCode::*;

    let RunePhysicalKey::Code(code) = physical else {
        return PhysicalKey::UNIDENTIFIED;
    };
    // The keypad aliases keep their own protocol codes when NumLock is off.
    if let RuneKey::Named(named) = logical {
        match (code, named) {
            (Numpad0, NamedKey::Insert) => return PhysicalKey::NUMPAD_INSERT,
            (Numpad1, NamedKey::End) => return PhysicalKey::NUMPAD_END,
            (Numpad2, NamedKey::ArrowDown) => return PhysicalKey::NUMPAD_DOWN,
            (Numpad3, NamedKey::PageDown) => return PhysicalKey::NUMPAD_PAGE_DOWN,
            (Numpad4, NamedKey::ArrowLeft) => return PhysicalKey::NUMPAD_LEFT,
            (Numpad5, NamedKey::Clear) => return PhysicalKey::NUMPAD_BEGIN,
            (Numpad6, NamedKey::ArrowRight) => return PhysicalKey::NUMPAD_RIGHT,
            (Numpad7, NamedKey::Home) => return PhysicalKey::NUMPAD_HOME,
            (Numpad8, NamedKey::ArrowUp) => return PhysicalKey::NUMPAD_UP,
            (Numpad9, NamedKey::PageUp) => return PhysicalKey::NUMPAD_PAGE_UP,
            (NumpadDecimal, NamedKey::Delete) => return PhysicalKey::NUMPAD_DELETE,
            _ => (),
        }
    }
    // Both libraries use the W3C physical key names and independent enum values.
    match code {
        Backquote => PhysicalKey::BACKQUOTE,
        Backslash => PhysicalKey::BACKSLASH,
        BracketLeft => PhysicalKey::BRACKET_LEFT,
        BracketRight => PhysicalKey::BRACKET_RIGHT,
        Comma => PhysicalKey::COMMA,
        Digit0 => PhysicalKey::DIGIT_0,
        Digit1 => PhysicalKey::DIGIT_1,
        Digit2 => PhysicalKey::DIGIT_2,
        Digit3 => PhysicalKey::DIGIT_3,
        Digit4 => PhysicalKey::DIGIT_4,
        Digit5 => PhysicalKey::DIGIT_5,
        Digit6 => PhysicalKey::DIGIT_6,
        Digit7 => PhysicalKey::DIGIT_7,
        Digit8 => PhysicalKey::DIGIT_8,
        Digit9 => PhysicalKey::DIGIT_9,
        Equal => PhysicalKey::EQUAL,
        IntlBackslash => PhysicalKey::INTL_BACKSLASH,
        IntlRo => PhysicalKey::INTL_RO,
        IntlYen => PhysicalKey::INTL_YEN,
        KeyA => PhysicalKey::A,
        KeyB => PhysicalKey::B,
        KeyC => PhysicalKey::C,
        KeyD => PhysicalKey::D,
        KeyE => PhysicalKey::E,
        KeyF => PhysicalKey::F,
        KeyG => PhysicalKey::G,
        KeyH => PhysicalKey::H,
        KeyI => PhysicalKey::I,
        KeyJ => PhysicalKey::J,
        KeyK => PhysicalKey::K,
        KeyL => PhysicalKey::L,
        KeyM => PhysicalKey::M,
        KeyN => PhysicalKey::N,
        KeyO => PhysicalKey::O,
        KeyP => PhysicalKey::P,
        KeyQ => PhysicalKey::Q,
        KeyR => PhysicalKey::R,
        KeyS => PhysicalKey::S,
        KeyT => PhysicalKey::T,
        KeyU => PhysicalKey::U,
        KeyV => PhysicalKey::V,
        KeyW => PhysicalKey::W,
        KeyX => PhysicalKey::X,
        KeyY => PhysicalKey::Y,
        KeyZ => PhysicalKey::Z,
        Minus => PhysicalKey::MINUS,
        Period => PhysicalKey::PERIOD,
        Quote => PhysicalKey::QUOTE,
        Semicolon => PhysicalKey::SEMICOLON,
        Slash => PhysicalKey::SLASH,
        AltLeft => PhysicalKey::ALT_LEFT,
        AltRight => PhysicalKey::ALT_RIGHT,
        Backspace => PhysicalKey::BACKSPACE,
        CapsLock => PhysicalKey::CAPS_LOCK,
        ContextMenu => PhysicalKey::CONTEXT_MENU,
        ControlLeft => PhysicalKey::CONTROL_LEFT,
        ControlRight => PhysicalKey::CONTROL_RIGHT,
        Enter => PhysicalKey::ENTER,
        SuperLeft => PhysicalKey::META_LEFT,
        SuperRight => PhysicalKey::META_RIGHT,
        ShiftLeft => PhysicalKey::SHIFT_LEFT,
        ShiftRight => PhysicalKey::SHIFT_RIGHT,
        Space => PhysicalKey::SPACE,
        Tab => PhysicalKey::TAB,
        Convert => PhysicalKey::CONVERT,
        KanaMode => PhysicalKey::KANA_MODE,
        NonConvert => PhysicalKey::NON_CONVERT,
        Delete => PhysicalKey::DELETE,
        End => PhysicalKey::END,
        Help => PhysicalKey::HELP,
        Home => PhysicalKey::HOME,
        Insert => PhysicalKey::INSERT,
        PageDown => PhysicalKey::PAGE_DOWN,
        PageUp => PhysicalKey::PAGE_UP,
        ArrowDown => PhysicalKey::ARROW_DOWN,
        ArrowLeft => PhysicalKey::ARROW_LEFT,
        ArrowRight => PhysicalKey::ARROW_RIGHT,
        ArrowUp => PhysicalKey::ARROW_UP,
        NumLock => PhysicalKey::NUM_LOCK,
        Numpad0 => PhysicalKey::NUMPAD_0,
        Numpad1 => PhysicalKey::NUMPAD_1,
        Numpad2 => PhysicalKey::NUMPAD_2,
        Numpad3 => PhysicalKey::NUMPAD_3,
        Numpad4 => PhysicalKey::NUMPAD_4,
        Numpad5 => PhysicalKey::NUMPAD_5,
        Numpad6 => PhysicalKey::NUMPAD_6,
        Numpad7 => PhysicalKey::NUMPAD_7,
        Numpad8 => PhysicalKey::NUMPAD_8,
        Numpad9 => PhysicalKey::NUMPAD_9,
        NumpadAdd => PhysicalKey::NUMPAD_ADD,
        NumpadBackspace => PhysicalKey::NUMPAD_BACKSPACE,
        NumpadClear => PhysicalKey::NUMPAD_CLEAR,
        NumpadClearEntry => PhysicalKey::NUMPAD_CLEAR_ENTRY,
        NumpadComma => PhysicalKey::NUMPAD_SEPARATOR,
        NumpadDecimal => PhysicalKey::NUMPAD_DECIMAL,
        NumpadDivide => PhysicalKey::NUMPAD_DIVIDE,
        NumpadEnter => PhysicalKey::NUMPAD_ENTER,
        NumpadEqual => PhysicalKey::NUMPAD_EQUAL,
        NumpadMemoryAdd => PhysicalKey::NUMPAD_MEMORY_ADD,
        NumpadMemoryClear => PhysicalKey::NUMPAD_MEMORY_CLEAR,
        NumpadMemoryRecall => PhysicalKey::NUMPAD_MEMORY_RECALL,
        NumpadMemoryStore => PhysicalKey::NUMPAD_MEMORY_STORE,
        NumpadMemorySubtract => PhysicalKey::NUMPAD_MEMORY_SUBTRACT,
        NumpadMultiply => PhysicalKey::NUMPAD_MULTIPLY,
        NumpadParenLeft => PhysicalKey::NUMPAD_PAREN_LEFT,
        NumpadParenRight => PhysicalKey::NUMPAD_PAREN_RIGHT,
        NumpadSubtract => PhysicalKey::NUMPAD_SUBTRACT,
        Escape => PhysicalKey::ESCAPE,
        F1 => PhysicalKey::F1,
        F2 => PhysicalKey::F2,
        F3 => PhysicalKey::F3,
        F4 => PhysicalKey::F4,
        F5 => PhysicalKey::F5,
        F6 => PhysicalKey::F6,
        F7 => PhysicalKey::F7,
        F8 => PhysicalKey::F8,
        F9 => PhysicalKey::F9,
        F10 => PhysicalKey::F10,
        F11 => PhysicalKey::F11,
        F12 => PhysicalKey::F12,
        F13 => PhysicalKey::F13,
        F14 => PhysicalKey::F14,
        F15 => PhysicalKey::F15,
        F16 => PhysicalKey::F16,
        F17 => PhysicalKey::F17,
        F18 => PhysicalKey::F18,
        F19 => PhysicalKey::F19,
        F20 => PhysicalKey::F20,
        F21 => PhysicalKey::F21,
        F22 => PhysicalKey::F22,
        F23 => PhysicalKey::F23,
        F24 => PhysicalKey::F24,
        F25 => PhysicalKey::F25,
        Fn => PhysicalKey::FN,
        FnLock => PhysicalKey::FN_LOCK,
        PrintScreen => PhysicalKey::PRINT_SCREEN,
        ScrollLock => PhysicalKey::SCROLL_LOCK,
        Pause => PhysicalKey::PAUSE,
        BrowserBack => PhysicalKey::BROWSER_BACK,
        BrowserFavorites => PhysicalKey::BROWSER_FAVORITES,
        BrowserForward => PhysicalKey::BROWSER_FORWARD,
        BrowserHome => PhysicalKey::BROWSER_HOME,
        BrowserRefresh => PhysicalKey::BROWSER_REFRESH,
        BrowserSearch => PhysicalKey::BROWSER_SEARCH,
        BrowserStop => PhysicalKey::BROWSER_STOP,
        Eject => PhysicalKey::EJECT,
        LaunchApp1 => PhysicalKey::LAUNCH_APP_1,
        LaunchApp2 => PhysicalKey::LAUNCH_APP_2,
        LaunchMail => PhysicalKey::LAUNCH_MAIL,
        MediaPlayPause => PhysicalKey::MEDIA_PLAY_PAUSE,
        MediaSelect => PhysicalKey::MEDIA_SELECT,
        MediaStop => PhysicalKey::MEDIA_STOP,
        MediaTrackNext => PhysicalKey::MEDIA_TRACK_NEXT,
        MediaTrackPrevious => PhysicalKey::MEDIA_TRACK_PREVIOUS,
        Power => PhysicalKey::POWER,
        Sleep => PhysicalKey::SLEEP,
        AudioVolumeDown => PhysicalKey::AUDIO_VOLUME_DOWN,
        AudioVolumeMute => PhysicalKey::AUDIO_VOLUME_MUTE,
        AudioVolumeUp => PhysicalKey::AUDIO_VOLUME_UP,
        WakeUp => PhysicalKey::WAKE_UP,
        Copy => PhysicalKey::COPY,
        Cut => PhysicalKey::CUT,
        Paste => PhysicalKey::PASTE,
        _ => PhysicalKey::UNIDENTIFIED,
    }
}

pub(crate) fn terminal_key(
    logical: &RuneKey,
    vk: u16,
    original_vk: u16,
    scan: u8,
    mods: Modifiers,
    composing: bool,
) -> Option<Key> {
    match logical {
        RuneKey::Named(NamedKey::ArrowUp) => Some(Key::Up),
        RuneKey::Named(NamedKey::ArrowDown) => Some(Key::Down),
        RuneKey::Named(NamedKey::ArrowLeft) => Some(Key::Left),
        RuneKey::Named(NamedKey::ArrowRight) => Some(Key::Right),
        RuneKey::Named(NamedKey::Home) => Some(Key::Home),
        RuneKey::Named(NamedKey::End) => Some(Key::End),
        RuneKey::Named(NamedKey::Insert) => Some(Key::Insert),
        RuneKey::Named(NamedKey::Delete) => Some(Key::Delete),
        RuneKey::Named(NamedKey::PageUp) => Some(Key::PageUp),
        RuneKey::Named(NamedKey::PageDown) => Some(Key::PageDown),
        RuneKey::Named(NamedKey::Enter) => Some(Key::Enter),
        RuneKey::Named(NamedKey::Tab) => Some(Key::Tab),
        RuneKey::Named(NamedKey::Backspace) => Some(Key::Backspace),
        RuneKey::Named(NamedKey::Escape) => Some(Key::Escape),
        RuneKey::Named(_) if (VK_F1..=VK_F24).contains(&vk) => {
            Some(Key::Function((vk - VK_F1 + 1) as u8))
        }
        _ if vk == VK_SPACE && mods.ctrl && !mods.alt => Some(Key::Space),
        _ if mods.ctrl && !mods.alt && !composing && (0x41..=0x5a).contains(&vk) => {
            Some(Key::ControlLetter {
                letter: original_vk as u8,
                scan,
            })
        }
        _ => None,
    }
}
