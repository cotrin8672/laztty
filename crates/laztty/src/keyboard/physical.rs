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
    direct_key(code)
}

macro_rules! direct_keys {
    ($($name:ident = $code:literal => $native:ident $(/ $gui:ident)?),+ $(,)?) => {
        fn direct_key(code: KeyCode) -> PhysicalKey {
            match code {
                $($(KeyCode::$gui => PhysicalKey::$name,)?)+
                _ => PhysicalKey::UNIDENTIFIED,
            }
        }
    };
}

laztty_terminal_api::for_each_physical_key!(direct_keys);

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

#[cfg(test)]
mod tests {
    use super::*;
    use rune_window::keyboard::{NativeKey, NativeKeyCode};

    macro_rules! count_direct_keys {
        ($($name:ident = $code:literal => $native:ident $(/ $gui:ident)?),+ $(,)?) => {
            const DIRECT_KEY_COUNT: usize = 0 $(+ count_direct_keys!(@one $($gui)?))+;
        };
        (@one $gui:ident) => { 1 };
        (@one) => { 0 };
    }

    laztty_terminal_api::for_each_physical_key!(count_direct_keys);

    #[test]
    fn physical_key_maps_direct_keys_overrides_and_unidentified() {
        assert_eq!(DIRECT_KEY_COUNT, 163);
        let plain = RuneKey::Unidentified(NativeKey::Unidentified);
        assert_eq!(
            physical_key(RunePhysicalKey::Code(KeyCode::KeyA), &plain),
            PhysicalKey::A
        );
        assert_eq!(
            physical_key(RunePhysicalKey::Code(KeyCode::SuperLeft), &plain),
            PhysicalKey::META_LEFT
        );
        assert_eq!(
            physical_key(RunePhysicalKey::Code(KeyCode::SuperRight), &plain),
            PhysicalKey::META_RIGHT
        );
        assert_eq!(
            physical_key(RunePhysicalKey::Code(KeyCode::NumpadComma), &plain),
            PhysicalKey::NUMPAD_SEPARATOR
        );
        assert_eq!(
            physical_key(RunePhysicalKey::Code(KeyCode::Hyper), &plain),
            PhysicalKey::UNIDENTIFIED
        );
        assert_eq!(
            physical_key(
                RunePhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                &plain
            ),
            PhysicalKey::UNIDENTIFIED
        );
        assert_eq!(
            physical_key(
                RunePhysicalKey::Code(KeyCode::Numpad0),
                &RuneKey::Named(NamedKey::Insert)
            ),
            PhysicalKey::NUMPAD_INSERT
        );
        assert_eq!(
            physical_key(
                RunePhysicalKey::Code(KeyCode::Numpad0),
                &RuneKey::Character("0".into())
            ),
            PhysicalKey::NUMPAD_0
        );
        assert_eq!(
            physical_key(
                RunePhysicalKey::Code(KeyCode::NumpadDecimal),
                &RuneKey::Named(NamedKey::Delete)
            ),
            PhysicalKey::NUMPAD_DELETE
        );
    }
}
