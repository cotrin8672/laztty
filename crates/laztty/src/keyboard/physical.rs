use laztty_terminal_api::{Key, KeyModifiers, Modifiers, PhysicalKey};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use winit::{
    event::KeyEvent,
    keyboard::{Key as WinitKey, KeyCode, NamedKey, PhysicalKey as WinitPhysicalKey},
};

pub(crate) fn key_modifiers() -> KeyModifiers {
    // Winit's Windows modifier event omits lock states and modifier sides.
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

pub(crate) fn filter_alt_graph(mut native: KeyModifiers, winit: Modifiers) -> KeyModifiers {
    // Windows represents AltGr as Ctrl+Alt. Winit filters that pair using
    // its layout data before it reports aggregate modifier state.
    if native.right_alt && !winit.ctrl && !winit.alt {
        native.ctrl = false;
        native.alt = false;
        native.right_ctrl = false;
        native.right_alt = false;
    }
    native
}

pub(crate) fn key_text<'a>(event: &'a KeyEvent, late_text: Option<&'a str>) -> Option<&'a str> {
    // A late CHAR belongs to this scan even if winit attached another
    // scan's text to the key event. Controls are encoded from key and mods.
    let printable = |text: &&str| !text.is_empty() && !text.chars().any(char::is_control);
    if let Some(text) = late_text {
        return Some(text).filter(printable);
    }
    event.text.as_deref().filter(printable).or_else(|| {
        if let WinitKey::Character(text) = &event.logical_key {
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

pub(crate) fn physical_key(physical: WinitPhysicalKey, logical: &WinitKey) -> PhysicalKey {
    use KeyCode::*;

    let WinitPhysicalKey::Code(code) = physical else {
        return PhysicalKey::UNIDENTIFIED;
    };
    // The keypad aliases keep their own protocol codes when NumLock is off.
    if let WinitKey::Named(named) = logical {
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
    logical: &WinitKey,
    vk: u16,
    original_vk: u16,
    scan: u8,
    mods: Modifiers,
    composing: bool,
) -> Option<Key> {
    match logical {
        WinitKey::Named(NamedKey::ArrowUp) => Some(Key::Up),
        WinitKey::Named(NamedKey::ArrowDown) => Some(Key::Down),
        WinitKey::Named(NamedKey::ArrowLeft) => Some(Key::Left),
        WinitKey::Named(NamedKey::ArrowRight) => Some(Key::Right),
        WinitKey::Named(NamedKey::Home) => Some(Key::Home),
        WinitKey::Named(NamedKey::End) => Some(Key::End),
        WinitKey::Named(NamedKey::Insert) => Some(Key::Insert),
        WinitKey::Named(NamedKey::Delete) => Some(Key::Delete),
        WinitKey::Named(NamedKey::PageUp) => Some(Key::PageUp),
        WinitKey::Named(NamedKey::PageDown) => Some(Key::PageDown),
        WinitKey::Named(NamedKey::Enter) => Some(Key::Enter),
        WinitKey::Named(NamedKey::Tab) => Some(Key::Tab),
        WinitKey::Named(NamedKey::Backspace) => Some(Key::Backspace),
        WinitKey::Named(NamedKey::Escape) => Some(Key::Escape),
        WinitKey::Named(_) if (VK_F1..=VK_F24).contains(&vk) => {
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

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{NativeKey, NativeKeyCode};

    #[test]
    fn physical_key_covers_every_mapped_winit_code_and_keypad_override() {
        use KeyCode::*;
        let plain = WinitKey::Unidentified(NativeKey::Unidentified);
        let overrides = [
            (Numpad0, NamedKey::Insert, PhysicalKey::NUMPAD_INSERT),
            (Numpad1, NamedKey::End, PhysicalKey::NUMPAD_END),
            (Numpad2, NamedKey::ArrowDown, PhysicalKey::NUMPAD_DOWN),
            (Numpad3, NamedKey::PageDown, PhysicalKey::NUMPAD_PAGE_DOWN),
            (Numpad4, NamedKey::ArrowLeft, PhysicalKey::NUMPAD_LEFT),
            (Numpad5, NamedKey::Clear, PhysicalKey::NUMPAD_BEGIN),
            (Numpad6, NamedKey::ArrowRight, PhysicalKey::NUMPAD_RIGHT),
            (Numpad7, NamedKey::Home, PhysicalKey::NUMPAD_HOME),
            (Numpad8, NamedKey::ArrowUp, PhysicalKey::NUMPAD_UP),
            (Numpad9, NamedKey::PageUp, PhysicalKey::NUMPAD_PAGE_UP),
            (NumpadDecimal, NamedKey::Delete, PhysicalKey::NUMPAD_DELETE),
        ];
        for (code, named, expected) in overrides {
            assert_eq!(
                physical_key(WinitPhysicalKey::Code(code), &WinitKey::Named(named)),
                expected
            );
        }
        let direct = [
            (Backquote, PhysicalKey::BACKQUOTE),
            (Backslash, PhysicalKey::BACKSLASH),
            (BracketLeft, PhysicalKey::BRACKET_LEFT),
            (BracketRight, PhysicalKey::BRACKET_RIGHT),
            (Comma, PhysicalKey::COMMA),
            (Digit0, PhysicalKey::DIGIT_0),
            (Digit1, PhysicalKey::DIGIT_1),
            (Digit2, PhysicalKey::DIGIT_2),
            (Digit3, PhysicalKey::DIGIT_3),
            (Digit4, PhysicalKey::DIGIT_4),
            (Digit5, PhysicalKey::DIGIT_5),
            (Digit6, PhysicalKey::DIGIT_6),
            (Digit7, PhysicalKey::DIGIT_7),
            (Digit8, PhysicalKey::DIGIT_8),
            (Digit9, PhysicalKey::DIGIT_9),
            (Equal, PhysicalKey::EQUAL),
            (IntlBackslash, PhysicalKey::INTL_BACKSLASH),
            (IntlRo, PhysicalKey::INTL_RO),
            (IntlYen, PhysicalKey::INTL_YEN),
            (KeyA, PhysicalKey::A),
            (KeyB, PhysicalKey::B),
            (KeyC, PhysicalKey::C),
            (KeyD, PhysicalKey::D),
            (KeyE, PhysicalKey::E),
            (KeyF, PhysicalKey::F),
            (KeyG, PhysicalKey::G),
            (KeyH, PhysicalKey::H),
            (KeyI, PhysicalKey::I),
            (KeyJ, PhysicalKey::J),
            (KeyK, PhysicalKey::K),
            (KeyL, PhysicalKey::L),
            (KeyM, PhysicalKey::M),
            (KeyN, PhysicalKey::N),
            (KeyO, PhysicalKey::O),
            (KeyP, PhysicalKey::P),
            (KeyQ, PhysicalKey::Q),
            (KeyR, PhysicalKey::R),
            (KeyS, PhysicalKey::S),
            (KeyT, PhysicalKey::T),
            (KeyU, PhysicalKey::U),
            (KeyV, PhysicalKey::V),
            (KeyW, PhysicalKey::W),
            (KeyX, PhysicalKey::X),
            (KeyY, PhysicalKey::Y),
            (KeyZ, PhysicalKey::Z),
            (Minus, PhysicalKey::MINUS),
            (Period, PhysicalKey::PERIOD),
            (Quote, PhysicalKey::QUOTE),
            (Semicolon, PhysicalKey::SEMICOLON),
            (Slash, PhysicalKey::SLASH),
            (AltLeft, PhysicalKey::ALT_LEFT),
            (AltRight, PhysicalKey::ALT_RIGHT),
            (Backspace, PhysicalKey::BACKSPACE),
            (CapsLock, PhysicalKey::CAPS_LOCK),
            (ContextMenu, PhysicalKey::CONTEXT_MENU),
            (ControlLeft, PhysicalKey::CONTROL_LEFT),
            (ControlRight, PhysicalKey::CONTROL_RIGHT),
            (Enter, PhysicalKey::ENTER),
            (SuperLeft, PhysicalKey::META_LEFT),
            (SuperRight, PhysicalKey::META_RIGHT),
            (ShiftLeft, PhysicalKey::SHIFT_LEFT),
            (ShiftRight, PhysicalKey::SHIFT_RIGHT),
            (Space, PhysicalKey::SPACE),
            (Tab, PhysicalKey::TAB),
            (Convert, PhysicalKey::CONVERT),
            (KanaMode, PhysicalKey::KANA_MODE),
            (NonConvert, PhysicalKey::NON_CONVERT),
            (Delete, PhysicalKey::DELETE),
            (End, PhysicalKey::END),
            (Help, PhysicalKey::HELP),
            (Home, PhysicalKey::HOME),
            (Insert, PhysicalKey::INSERT),
            (PageDown, PhysicalKey::PAGE_DOWN),
            (PageUp, PhysicalKey::PAGE_UP),
            (ArrowDown, PhysicalKey::ARROW_DOWN),
            (ArrowLeft, PhysicalKey::ARROW_LEFT),
            (ArrowRight, PhysicalKey::ARROW_RIGHT),
            (ArrowUp, PhysicalKey::ARROW_UP),
            (NumLock, PhysicalKey::NUM_LOCK),
            (Numpad0, PhysicalKey::NUMPAD_0),
            (Numpad1, PhysicalKey::NUMPAD_1),
            (Numpad2, PhysicalKey::NUMPAD_2),
            (Numpad3, PhysicalKey::NUMPAD_3),
            (Numpad4, PhysicalKey::NUMPAD_4),
            (Numpad5, PhysicalKey::NUMPAD_5),
            (Numpad6, PhysicalKey::NUMPAD_6),
            (Numpad7, PhysicalKey::NUMPAD_7),
            (Numpad8, PhysicalKey::NUMPAD_8),
            (Numpad9, PhysicalKey::NUMPAD_9),
            (NumpadAdd, PhysicalKey::NUMPAD_ADD),
            (NumpadBackspace, PhysicalKey::NUMPAD_BACKSPACE),
            (NumpadClear, PhysicalKey::NUMPAD_CLEAR),
            (NumpadClearEntry, PhysicalKey::NUMPAD_CLEAR_ENTRY),
            (NumpadComma, PhysicalKey::NUMPAD_SEPARATOR),
            (NumpadDecimal, PhysicalKey::NUMPAD_DECIMAL),
            (NumpadDivide, PhysicalKey::NUMPAD_DIVIDE),
            (NumpadEnter, PhysicalKey::NUMPAD_ENTER),
            (NumpadEqual, PhysicalKey::NUMPAD_EQUAL),
            (NumpadMemoryAdd, PhysicalKey::NUMPAD_MEMORY_ADD),
            (NumpadMemoryClear, PhysicalKey::NUMPAD_MEMORY_CLEAR),
            (NumpadMemoryRecall, PhysicalKey::NUMPAD_MEMORY_RECALL),
            (NumpadMemoryStore, PhysicalKey::NUMPAD_MEMORY_STORE),
            (NumpadMemorySubtract, PhysicalKey::NUMPAD_MEMORY_SUBTRACT),
            (NumpadMultiply, PhysicalKey::NUMPAD_MULTIPLY),
            (NumpadParenLeft, PhysicalKey::NUMPAD_PAREN_LEFT),
            (NumpadParenRight, PhysicalKey::NUMPAD_PAREN_RIGHT),
            (NumpadSubtract, PhysicalKey::NUMPAD_SUBTRACT),
            (Escape, PhysicalKey::ESCAPE),
            (F1, PhysicalKey::F1),
            (F2, PhysicalKey::F2),
            (F3, PhysicalKey::F3),
            (F4, PhysicalKey::F4),
            (F5, PhysicalKey::F5),
            (F6, PhysicalKey::F6),
            (F7, PhysicalKey::F7),
            (F8, PhysicalKey::F8),
            (F9, PhysicalKey::F9),
            (F10, PhysicalKey::F10),
            (F11, PhysicalKey::F11),
            (F12, PhysicalKey::F12),
            (F13, PhysicalKey::F13),
            (F14, PhysicalKey::F14),
            (F15, PhysicalKey::F15),
            (F16, PhysicalKey::F16),
            (F17, PhysicalKey::F17),
            (F18, PhysicalKey::F18),
            (F19, PhysicalKey::F19),
            (F20, PhysicalKey::F20),
            (F21, PhysicalKey::F21),
            (F22, PhysicalKey::F22),
            (F23, PhysicalKey::F23),
            (F24, PhysicalKey::F24),
            (F25, PhysicalKey::F25),
            (Fn, PhysicalKey::FN),
            (FnLock, PhysicalKey::FN_LOCK),
            (PrintScreen, PhysicalKey::PRINT_SCREEN),
            (ScrollLock, PhysicalKey::SCROLL_LOCK),
            (Pause, PhysicalKey::PAUSE),
            (BrowserBack, PhysicalKey::BROWSER_BACK),
            (BrowserFavorites, PhysicalKey::BROWSER_FAVORITES),
            (BrowserForward, PhysicalKey::BROWSER_FORWARD),
            (BrowserHome, PhysicalKey::BROWSER_HOME),
            (BrowserRefresh, PhysicalKey::BROWSER_REFRESH),
            (BrowserSearch, PhysicalKey::BROWSER_SEARCH),
            (BrowserStop, PhysicalKey::BROWSER_STOP),
            (Eject, PhysicalKey::EJECT),
            (LaunchApp1, PhysicalKey::LAUNCH_APP_1),
            (LaunchApp2, PhysicalKey::LAUNCH_APP_2),
            (LaunchMail, PhysicalKey::LAUNCH_MAIL),
            (MediaPlayPause, PhysicalKey::MEDIA_PLAY_PAUSE),
            (MediaSelect, PhysicalKey::MEDIA_SELECT),
            (MediaStop, PhysicalKey::MEDIA_STOP),
            (MediaTrackNext, PhysicalKey::MEDIA_TRACK_NEXT),
            (MediaTrackPrevious, PhysicalKey::MEDIA_TRACK_PREVIOUS),
            (Power, PhysicalKey::POWER),
            (Sleep, PhysicalKey::SLEEP),
            (AudioVolumeDown, PhysicalKey::AUDIO_VOLUME_DOWN),
            (AudioVolumeMute, PhysicalKey::AUDIO_VOLUME_MUTE),
            (AudioVolumeUp, PhysicalKey::AUDIO_VOLUME_UP),
            (WakeUp, PhysicalKey::WAKE_UP),
            (Copy, PhysicalKey::COPY),
            (Cut, PhysicalKey::CUT),
            (Paste, PhysicalKey::PASTE),
        ];
        for (code, expected) in direct {
            assert_eq!(physical_key(WinitPhysicalKey::Code(code), &plain), expected);
        }
        assert_eq!(
            physical_key(WinitPhysicalKey::Code(Hyper), &plain),
            PhysicalKey::UNIDENTIFIED
        );
        assert_eq!(
            physical_key(
                WinitPhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                &plain
            ),
            PhysicalKey::UNIDENTIFIED
        );
    }

    #[test]
    fn terminal_key_maps_named_function_and_control_keys() {
        let none = Modifiers::default();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::ArrowUp), 0, 0, 0, none, false),
            Some(Key::Up)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::ArrowDown), 0, 0, 0, none, false),
            Some(Key::Down)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::ArrowLeft), 0, 0, 0, none, false),
            Some(Key::Left)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::ArrowRight), 0, 0, 0, none, false),
            Some(Key::Right)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Home), 0, 0, 0, none, false),
            Some(Key::Home)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::End), 0, 0, 0, none, false),
            Some(Key::End)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Insert), 0, 0, 0, none, false),
            Some(Key::Insert)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Delete), 0, 0, 0, none, false),
            Some(Key::Delete)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::PageUp), 0, 0, 0, none, false),
            Some(Key::PageUp)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::PageDown), 0, 0, 0, none, false),
            Some(Key::PageDown)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Enter), 0, 0, 0, none, false),
            Some(Key::Enter)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Tab), 0, 0, 0, none, false),
            Some(Key::Tab)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Backspace), 0, 0, 0, none, false),
            Some(Key::Backspace)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::Escape), 0, 0, 0, none, false),
            Some(Key::Escape)
        ));
        assert!(matches!(
            terminal_key(&WinitKey::Named(NamedKey::F1), VK_F1, VK_F1, 0, none, false),
            Some(Key::Function(1))
        ));
        assert!(matches!(
            terminal_key(
                &WinitKey::Character(" ".into()),
                VK_SPACE,
                VK_SPACE,
                0,
                ctrl,
                false
            ),
            Some(Key::Space)
        ));
        assert!(matches!(
            terminal_key(
                &WinitKey::Character("a".into()),
                b'A'.into(),
                b'A'.into(),
                0x1e,
                ctrl,
                false
            ),
            Some(Key::ControlLetter {
                letter: b'A',
                scan: 0x1e,
            })
        ));
        assert!(
            terminal_key(
                &WinitKey::Character("a".into()),
                b'A'.into(),
                b'A'.into(),
                0x1e,
                none,
                false
            )
            .is_none()
        );
    }
}
