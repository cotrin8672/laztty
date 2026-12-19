use std::collections::HashSet;

use laztty_surface::ForwardChord;
use serde::Deserialize;
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VIRTUAL_KEY, VK_CONTROL,
    VK_LCONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RWIN, VK_SHIFT,
};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode;

use super::NativePageEvent;

#[derive(Default)]
pub(super) struct ForwardKeys {
    chords: Vec<Chord>,
    captured: HashSet<(u32, u32)>,
    version: u64,
}

struct Chord {
    wire: ForwardChord,
    key: ChordKey,
    modifiers: ModifiersState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChordKey {
    Physical(KeyCode),
    Character(char),
}

#[derive(Deserialize)]
pub(super) struct PrintableKey {
    pub(super) nonce: String,
    #[serde(rename = "inputLease")]
    pub(super) input_lease: String,
    version: String,
    index: usize,
    code: String,
    text: char,
    shift: bool,
    meta: bool,
    #[serde(rename = "altGr")]
    alt_gr: bool,
    pub(super) vk: u16,
    pub(super) repeat: bool,
}

impl PrintableKey {
    pub(super) fn shortcut_modifiers(&self) -> laztty_terminal_api::KeyModifiers {
        laztty_terminal_api::KeyModifiers {
            shift: self.shift,
            super_key: self.meta,
            ..Default::default()
        }
    }
}

impl ForwardKeys {
    pub(super) fn replace(&mut self, chords: &[ForwardChord]) {
        self.chords = chords.iter().filter_map(Chord::new).collect();
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn discard_pressed(&mut self) {
        self.captured.clear();
    }

    pub(super) fn printable_rules(&self) -> Value {
        let rules: Vec<_> = self
            .chords
            .iter()
            .enumerate()
            .filter_map(|(index, chord)| {
                if chord
                    .modifiers
                    .intersects(ModifiersState::CONTROL | ModifiersState::ALT)
                {
                    return None;
                }
                let shift = chord.modifiers.contains(ModifiersState::SHIFT);
                let meta = chord.modifiers.contains(ModifiersState::SUPER);
                match chord.key {
                    ChordKey::Physical(_) => {
                        let code = printable_code(chord.wire.key())?;
                        Some(json!({ "index": index, "code": code, "shift": shift, "meta": meta }))
                    }
                    ChordKey::Character(character) => {
                        Some(json!({ "index": index, "character": character, "meta": meta }))
                    }
                }
            })
            .collect();
        json!({ "version": self.version.to_string(), "rules": rules })
    }

    pub(super) fn printable(&self, input: &PrintableKey) -> Option<NativePageEvent> {
        if input.version != self.version.to_string() || input.text.is_control() || input.vk > 255 {
            return None;
        }
        let chord = self.chords.get(input.index)?;
        if chord
            .modifiers
            .intersects(ModifiersState::CONTROL | ModifiersState::ALT)
            || chord.modifiers.contains(ModifiersState::SUPER) != input.meta
        {
            return None;
        }
        let matches = match chord.key {
            ChordKey::Physical(_) => {
                !input.alt_gr
                    && chord.modifiers.contains(ModifiersState::SHIFT) == input.shift
                    && printable_code(chord.wire.key()).as_deref() == Some(input.code.as_str())
            }
            ChordKey::Character(character) => character == input.text,
        };
        matches.then(|| NativePageEvent::ForwardKey {
            chord: chord.wire.clone(),
            scan: 0,
            repeats: 1,
            text: Some(input.text),
        })
    }

    pub(super) fn handle(
        &mut self,
        args: &ICoreWebView2AcceleratorKeyPressedEventArgs,
        kind: COREWEBVIEW2_KEY_EVENT_KIND,
        status: COREWEBVIEW2_PHYSICAL_KEY_STATUS,
        vkey: u32,
    ) -> windows::core::Result<Option<NativePageEvent>> {
        if self.chords.is_empty() && self.captured.is_empty() {
            return Ok(None);
        }
        let code = status.ScanCode
            | if status.IsExtendedKey.as_bool() {
                0xe000
            } else {
                0
            };
        let identity = (vkey, code);
        match kind {
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_UP => {
                if self.captured.remove(&identity) {
                    // SAFETY: `args` is a live COM event-args pointer on this STA.
                    unsafe { args.SetHandled(true)? };
                }
                return Ok(None);
            }
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN => {}
            _ => return Ok(None),
        }

        let modifiers = current_modifiers();
        let physical = PhysicalKey::from_scancode(code);
        let has_punctuation_chord = self
            .chords
            .iter()
            .any(|chord| matches!(chord.key, ChordKey::Character(_)));
        let (logical, alt_gr) = if has_punctuation_chord {
            let unmodified = translated_char(vkey, status.ScanCode, true);
            let actual_alt_gr = modifiers.contains(ModifiersState::CONTROL | ModifiersState::ALT)
                // SAFETY: `GetKeyState` takes only a virtual-key value.
                && unsafe {
                    GetKeyState(i32::from(VK_RMENU.0)) < 0
                        && GetKeyState(i32::from(VK_LMENU.0)) >= 0
                };
            let typed = actual_alt_gr
                .then(|| translated_char(vkey, status.ScanCode, false))
                .flatten()
                .filter(|value| value.is_ascii_punctuation() && Some(*value) != unmodified);
            (typed.or(unmodified), typed.is_some())
        } else {
            (None, false)
        };
        let chord = self
            .chords
            .iter()
            .find(|chord| chord.matches(physical, logical, modifiers, alt_gr));
        if let Some(chord) = chord {
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe { args.SetHandled(true)? };
            self.captured.insert(identity);
            return Ok(Some(NativePageEvent::ForwardKey {
                chord: chord.wire.clone(),
                scan: status.ScanCode as u8,
                repeats: status.RepeatCount.clamp(1, u32::from(u16::MAX)) as u16,
                text: translated_char(vkey, status.ScanCode, false),
            }));
        }
        if self.captured.contains(&identity) {
            // SAFETY: `args` is a live COM event-args pointer on this STA.
            unsafe { args.SetHandled(true)? };
        }
        Ok(None)
    }
}

fn printable_code(name: &str) -> Option<String> {
    match name.as_bytes() {
        [letter @ b'a'..=b'z'] => Some(format!("Key{}", char::from(letter.to_ascii_uppercase()))),
        [digit @ b'0'..=b'9'] => Some(format!("Digit{}", char::from(*digit))),
        [b' '] => Some("Space".into()),
        _ => None,
    }
}

impl Chord {
    fn new(wire: &ForwardChord) -> Option<Self> {
        let mut modifiers = ModifiersState::empty();
        for modifier in wire.mods() {
            modifiers |= match modifier.as_str() {
                "ctrl" => ModifiersState::CONTROL,
                "alt" => ModifiersState::ALT,
                "shift" => ModifiersState::SHIFT,
                "meta" => ModifiersState::SUPER,
                _ => return None,
            };
        }
        let key = if let [byte] = wire.key().as_bytes()
            && byte.is_ascii_punctuation()
        {
            ChordKey::Character(char::from(*byte))
        } else {
            ChordKey::Physical(physical_key(wire.key())?)
        };
        Some(Self {
            wire: wire.clone(),
            key,
            modifiers,
        })
    }

    fn matches(
        &self,
        physical: PhysicalKey,
        logical: Option<char>,
        modifiers: ModifiersState,
        alt_gr: bool,
    ) -> bool {
        match self.key {
            ChordKey::Physical(code) => {
                physical == PhysicalKey::Code(code) && self.modifiers == modifiers
            }
            ChordKey::Character(value) => {
                let ignored = if alt_gr {
                    ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::ALT
                } else {
                    ModifiersState::SHIFT
                };
                logical == Some(value)
                    && self.modifiers.difference(ModifiersState::SHIFT)
                        == modifiers.difference(ignored)
            }
        }
    }
}

fn physical_key(key: &str) -> Option<KeyCode> {
    use KeyCode::*;

    const LETTERS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    Some(match key {
        "tab" | "backtab" => Tab,
        "f1" => F1,
        "f2" => F2,
        "f3" => F3,
        "f4" => F4,
        "f5" => F5,
        "f6" => F6,
        "f7" => F7,
        "f8" => F8,
        "f9" => F9,
        "f10" => F10,
        "f11" => F11,
        "f12" => F12,
        "esc" => Escape,
        " " => Space,
        "up" => ArrowUp,
        "down" => ArrowDown,
        "left" => ArrowLeft,
        "right" => ArrowRight,
        "pageup" => PageUp,
        "pagedown" => PageDown,
        "home" => Home,
        "end" => End,
        "enter" => Enter,
        "backspace" => Backspace,
        "delete" => Delete,
        _ => match key.as_bytes() {
            [byte @ b'a'..=b'z'] => LETTERS[usize::from(byte - b'a')],
            [byte @ b'0'..=b'9'] => DIGITS[usize::from(byte - b'0')],
            _ => return None,
        },
    })
}

pub(super) fn current_modifiers() -> ModifiersState {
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

fn translated_char(vkey: u32, scan: u32, ignore_ctrl_and_alt: bool) -> Option<char> {
    const PRESERVE_DEAD_KEY_STATE: u32 = 4;
    let mut state = [0u8; 256];
    // SAFETY: `state` is a 256-byte writable buffer as required by `GetKeyboardState`.
    if unsafe { GetKeyboardState(&mut state) }.is_err() {
        return None;
    }
    if ignore_ctrl_and_alt {
        // Ctrl and Alt select the chord while Shift selects the punctuation.
        for key in [
            VK_CONTROL,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_MENU,
            VK_LMENU,
            VK_RMENU,
        ] {
            state[usize::from(key.0)] = 0;
        }
    }
    let mut text = [0u16; 4];
    // SAFETY: `state` is a 256-byte keyboard state buffer and `text` has capacity for 4 UTF-16 units.
    let count = unsafe {
        ToUnicodeEx(
            vkey,
            scan,
            &state,
            &mut text,
            PRESERVE_DEAD_KEY_STATE,
            Some(GetKeyboardLayout(0)),
        )
    };
    let count = usize::try_from(count).ok()?;
    let mut decoded = char::decode_utf16(text.get(..count)?.iter().copied());
    let character = decoded.next()?.ok()?;
    decoded.next().is_none().then_some(character)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState;

    struct ThreadKeyboard {
        state: [u8; 256],
    }

    impl ThreadKeyboard {
        fn capture() -> Self {
            let mut state = [0u8; 256];
            // SAFETY: `state` is a writable 256-byte keyboard state buffer.
            unsafe { GetKeyboardState(&mut state).expect("capture keyboard state") };
            Self { state }
        }

        fn set_state(&self, state: &[u8; 256]) {
            // SAFETY: `state` is a valid 256-byte keyboard state buffer.
            unsafe { SetKeyboardState(state).expect("set keyboard state") };
        }
    }

    impl Drop for ThreadKeyboard {
        fn drop(&mut self) {
            // SAFETY: Restores the state captured on this test thread.
            unsafe {
                let _ = SetKeyboardState(&self.state);
            }
        }
    }

    #[test]
    fn punctuation_uses_the_produced_character_and_ignores_typing_modifiers() {
        let question = Chord::new(&ForwardChord::new(Vec::new(), "?")).unwrap();
        assert!(question.matches(
            PhysicalKey::Code(KeyCode::Slash),
            Some('?'),
            ModifiersState::SHIFT,
            false
        ));
        let at = Chord::new(&ForwardChord::new(Vec::new(), "@")).unwrap();
        let modifiers = ModifiersState::CONTROL | ModifiersState::ALT;
        assert!(at.matches(PhysicalKey::Code(KeyCode::KeyQ), Some('@'), modifiers, true));
        assert!(!at.matches(
            PhysicalKey::Code(KeyCode::KeyQ),
            Some('@'),
            modifiers,
            false
        ));
        let tab = Chord::new(&ForwardChord::new(vec!["shift".into()], "backtab")).unwrap();
        assert!(tab.matches(
            PhysicalKey::Code(KeyCode::Tab),
            None,
            ModifiersState::SHIFT,
            false
        ));
        assert!(!tab.matches(
            PhysicalKey::Code(KeyCode::Tab),
            None,
            ModifiersState::empty(),
            false
        ));
    }

    #[test]
    fn dom_fallback_matches_only_the_current_unmodified_printable_rule() {
        let mut keys = ForwardKeys::default();
        keys.replace(&[
            ForwardChord::new(Vec::new(), "?"),
            ForwardChord::new(vec!["ctrl".into()], "k"),
        ]);
        let fixture = |index: usize, version: u64| PrintableKey {
            nonce: "one-controller".into(),
            input_lease: "1".into(),
            version: version.to_string(),
            index,
            code: "Slash".into(),
            text: '?',
            shift: true,
            meta: false,
            alt_gr: false,
            vk: 191,
            repeat: false,
        };
        assert_eq!(keys.printable_rules()["rules"].as_array().unwrap().len(), 1);
        assert!(matches!(
            keys.printable(&fixture(0, 1)),
            Some(NativePageEvent::ForwardKey {
                text: Some('?'),
                ..
            })
        ));
        assert!(keys.printable(&fixture(1, 1)).is_none());
        keys.replace(&[]);
        assert!(keys.printable(&fixture(0, 1)).is_none());
    }

    #[test]
    fn translated_character_strips_ctrl_and_alt_from_the_thread_state() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_A, VK_B, VK_C, VK_D};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};

        let keyboard = ThreadKeyboard::capture();
        let mut modifiers = [0u8; 256];
        for key in [
            VK_CONTROL,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_MENU,
            VK_LMENU,
            VK_RMENU,
        ] {
            modifiers[usize::from(key.0)] = 0x80;
        }

        let mut checked = false;
        for key in [VK_A, VK_B, VK_C, VK_D] {
            let vkey = u32::from(key.0);
            // SAFETY: `MapVirtualKeyW` takes only value arguments.
            let scan = unsafe { MapVirtualKeyW(vkey, MAPVK_VK_TO_VSC) };
            if scan == 0 {
                continue;
            }
            keyboard.set_state(&[0u8; 256]);
            let baseline = translated_char(vkey, scan, false);
            if !baseline.is_some_and(|character| !character.is_control()) {
                continue;
            }
            keyboard.set_state(&modifiers);
            let unstripped = translated_char(vkey, scan, false);
            if unstripped == baseline {
                continue;
            }
            assert_eq!(translated_char(vkey, scan, true), baseline);
            checked = true;
            break;
        }
        assert!(checked, "no current-layout Ctrl-mapped letter key found");
    }

    #[test]
    fn current_modifiers_reads_the_thread_keyboard_state() {
        let keyboard = ThreadKeyboard::capture();
        let mut state = [0u8; 256];
        keyboard.set_state(&state);
        assert_eq!(current_modifiers(), ModifiersState::empty());

        for key in [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN] {
            state[usize::from(key.0)] = 0x80;
        }
        keyboard.set_state(&state);
        let all = ModifiersState::SHIFT
            | ModifiersState::CONTROL
            | ModifiersState::ALT
            | ModifiersState::SUPER;
        assert_eq!(current_modifiers(), all);

        state[usize::from(VK_LWIN.0)] = 0;
        state[usize::from(VK_RWIN.0)] = 0x80;
        keyboard.set_state(&state);
        assert_eq!(current_modifiers(), all);

        state[usize::from(VK_RWIN.0)] = 0;
        keyboard.set_state(&state);
        assert_eq!(
            current_modifiers(),
            ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::ALT
        );
    }
}
