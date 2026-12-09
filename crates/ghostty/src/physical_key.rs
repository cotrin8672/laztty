use libghostty_vt::key::Key;

/// A layout-independent key. Laztty session protocol v1 sends its numeric code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PhysicalKey(u32);

impl PhysicalKey {
    pub const fn from_code(code: u32) -> Self {
        Self(code)
    }

    pub const fn code(self) -> u32 {
        self.0
    }
}

// Keep the v1 wire values independent from the upstream enum discriminants.
macro_rules! physical_keys {
    ($($name:ident = $code:literal => $key:ident),+ $(,)?) => {
        impl PhysicalKey {
            $(pub const $name: Self = Self($code);)+

            /// The upstream key, or `None` for a code outside protocol v1.
            pub(crate) fn native(self) -> Option<Key> {
                match self.0 {
                    $($code => Some(Key::$key),)+
                    _ => None,
                }
            }
        }

        #[cfg(test)]
        const ALL_KEYS: &[PhysicalKey] = &[$(PhysicalKey::$name),+];
    };
}

physical_keys! {
    UNIDENTIFIED = 0 => Unidentified,
    BACKQUOTE = 1 => Backquote,
    BACKSLASH = 2 => Backslash,
    BRACKET_LEFT = 3 => BracketLeft,
    BRACKET_RIGHT = 4 => BracketRight,
    COMMA = 5 => Comma,
    DIGIT_0 = 6 => Digit0,
    DIGIT_1 = 7 => Digit1,
    DIGIT_2 = 8 => Digit2,
    DIGIT_3 = 9 => Digit3,
    DIGIT_4 = 10 => Digit4,
    DIGIT_5 = 11 => Digit5,
    DIGIT_6 = 12 => Digit6,
    DIGIT_7 = 13 => Digit7,
    DIGIT_8 = 14 => Digit8,
    DIGIT_9 = 15 => Digit9,
    EQUAL = 16 => Equal,
    INTL_BACKSLASH = 17 => IntlBackslash,
    INTL_RO = 18 => IntlRo,
    INTL_YEN = 19 => IntlYen,
    A = 20 => A,
    B = 21 => B,
    C = 22 => C,
    D = 23 => D,
    E = 24 => E,
    F = 25 => F,
    G = 26 => G,
    H = 27 => H,
    I = 28 => I,
    J = 29 => J,
    K = 30 => K,
    L = 31 => L,
    M = 32 => M,
    N = 33 => N,
    O = 34 => O,
    P = 35 => P,
    Q = 36 => Q,
    R = 37 => R,
    S = 38 => S,
    T = 39 => T,
    U = 40 => U,
    V = 41 => V,
    W = 42 => W,
    X = 43 => X,
    Y = 44 => Y,
    Z = 45 => Z,
    MINUS = 46 => Minus,
    PERIOD = 47 => Period,
    QUOTE = 48 => Quote,
    SEMICOLON = 49 => Semicolon,
    SLASH = 50 => Slash,
    ALT_LEFT = 51 => AltLeft,
    ALT_RIGHT = 52 => AltRight,
    BACKSPACE = 53 => Backspace,
    CAPS_LOCK = 54 => CapsLock,
    CONTEXT_MENU = 55 => ContextMenu,
    CONTROL_LEFT = 56 => ControlLeft,
    CONTROL_RIGHT = 57 => ControlRight,
    ENTER = 58 => Enter,
    META_LEFT = 59 => MetaLeft,
    META_RIGHT = 60 => MetaRight,
    SHIFT_LEFT = 61 => ShiftLeft,
    SHIFT_RIGHT = 62 => ShiftRight,
    SPACE = 63 => Space,
    TAB = 64 => Tab,
    CONVERT = 65 => Convert,
    KANA_MODE = 66 => KanaMode,
    NON_CONVERT = 67 => NonConvert,
    DELETE = 68 => Delete,
    END = 69 => End,
    HELP = 70 => Help,
    HOME = 71 => Home,
    INSERT = 72 => Insert,
    PAGE_DOWN = 73 => PageDown,
    PAGE_UP = 74 => PageUp,
    ARROW_DOWN = 75 => ArrowDown,
    ARROW_LEFT = 76 => ArrowLeft,
    ARROW_RIGHT = 77 => ArrowRight,
    ARROW_UP = 78 => ArrowUp,
    NUM_LOCK = 79 => NumLock,
    NUMPAD_0 = 80 => Numpad0,
    NUMPAD_1 = 81 => Numpad1,
    NUMPAD_2 = 82 => Numpad2,
    NUMPAD_3 = 83 => Numpad3,
    NUMPAD_4 = 84 => Numpad4,
    NUMPAD_5 = 85 => Numpad5,
    NUMPAD_6 = 86 => Numpad6,
    NUMPAD_7 = 87 => Numpad7,
    NUMPAD_8 = 88 => Numpad8,
    NUMPAD_9 = 89 => Numpad9,
    NUMPAD_ADD = 90 => NumpadAdd,
    NUMPAD_BACKSPACE = 91 => NumpadBackspace,
    NUMPAD_CLEAR = 92 => NumpadClear,
    NUMPAD_CLEAR_ENTRY = 93 => NumpadClearEntry,
    NUMPAD_COMMA = 94 => NumpadComma,
    NUMPAD_DECIMAL = 95 => NumpadDecimal,
    NUMPAD_DIVIDE = 96 => NumpadDivide,
    NUMPAD_ENTER = 97 => NumpadEnter,
    NUMPAD_EQUAL = 98 => NumpadEqual,
    NUMPAD_MEMORY_ADD = 99 => NumpadMemoryAdd,
    NUMPAD_MEMORY_CLEAR = 100 => NumpadMemoryClear,
    NUMPAD_MEMORY_RECALL = 101 => NumpadMemoryRecall,
    NUMPAD_MEMORY_STORE = 102 => NumpadMemoryStore,
    NUMPAD_MEMORY_SUBTRACT = 103 => NumpadMemorySubtract,
    NUMPAD_MULTIPLY = 104 => NumpadMultiply,
    NUMPAD_PAREN_LEFT = 105 => NumpadParenLeft,
    NUMPAD_PAREN_RIGHT = 106 => NumpadParenRight,
    NUMPAD_SUBTRACT = 107 => NumpadSubtract,
    NUMPAD_SEPARATOR = 108 => NumpadSeparator,
    NUMPAD_UP = 109 => NumpadUp,
    NUMPAD_DOWN = 110 => NumpadDown,
    NUMPAD_RIGHT = 111 => NumpadRight,
    NUMPAD_LEFT = 112 => NumpadLeft,
    NUMPAD_BEGIN = 113 => NumpadBegin,
    NUMPAD_HOME = 114 => NumpadHome,
    NUMPAD_END = 115 => NumpadEnd,
    NUMPAD_INSERT = 116 => NumpadInsert,
    NUMPAD_DELETE = 117 => NumpadDelete,
    NUMPAD_PAGE_UP = 118 => NumpadPageUp,
    NUMPAD_PAGE_DOWN = 119 => NumpadPageDown,
    ESCAPE = 120 => Escape,
    F1 = 121 => F1,
    F2 = 122 => F2,
    F3 = 123 => F3,
    F4 = 124 => F4,
    F5 = 125 => F5,
    F6 = 126 => F6,
    F7 = 127 => F7,
    F8 = 128 => F8,
    F9 = 129 => F9,
    F10 = 130 => F10,
    F11 = 131 => F11,
    F12 = 132 => F12,
    F13 = 133 => F13,
    F14 = 134 => F14,
    F15 = 135 => F15,
    F16 = 136 => F16,
    F17 = 137 => F17,
    F18 = 138 => F18,
    F19 = 139 => F19,
    F20 = 140 => F20,
    F21 = 141 => F21,
    F22 = 142 => F22,
    F23 = 143 => F23,
    F24 = 144 => F24,
    F25 = 145 => F25,
    FN = 146 => Fn,
    FN_LOCK = 147 => FnLock,
    PRINT_SCREEN = 148 => PrintScreen,
    SCROLL_LOCK = 149 => ScrollLock,
    PAUSE = 150 => Pause,
    BROWSER_BACK = 151 => BrowserBack,
    BROWSER_FAVORITES = 152 => BrowserFavorites,
    BROWSER_FORWARD = 153 => BrowserForward,
    BROWSER_HOME = 154 => BrowserHome,
    BROWSER_REFRESH = 155 => BrowserRefresh,
    BROWSER_SEARCH = 156 => BrowserSearch,
    BROWSER_STOP = 157 => BrowserStop,
    EJECT = 158 => Eject,
    LAUNCH_APP_1 = 159 => LaunchApp1,
    LAUNCH_APP_2 = 160 => LaunchApp2,
    LAUNCH_MAIL = 161 => LaunchMail,
    MEDIA_PLAY_PAUSE = 162 => MediaPlayPause,
    MEDIA_SELECT = 163 => MediaSelect,
    MEDIA_STOP = 164 => MediaStop,
    MEDIA_TRACK_NEXT = 165 => MediaTrackNext,
    MEDIA_TRACK_PREVIOUS = 166 => MediaTrackPrevious,
    POWER = 167 => Power,
    SLEEP = 168 => Sleep,
    AUDIO_VOLUME_DOWN = 169 => AudioVolumeDown,
    AUDIO_VOLUME_MUTE = 170 => AudioVolumeMute,
    AUDIO_VOLUME_UP = 171 => AudioVolumeUp,
    WAKE_UP = 172 => WakeUp,
    COPY = 173 => Copy,
    CUT = 174 => Cut,
    PASTE = 175 => Paste,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_v1_code_maps_to_the_upstream_key_with_the_same_number() {
        assert_eq!(ALL_KEYS.len(), 176);
        for (code, key) in ALL_KEYS.iter().enumerate() {
            assert_eq!(key.code() as usize, code);
            let native = key.native().expect("v1 key");
            assert_eq!(native as i32, code as i32, "{native:?}");
            assert_eq!(Key::try_from(code as i32).ok(), Some(native));
        }
        assert_eq!(PhysicalKey::from_code(176).native(), None);
        assert_eq!(PhysicalKey::from_code(u32::MAX).native(), None);
    }
}
