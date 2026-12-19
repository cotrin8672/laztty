pub use laztty_terminal_api::{
    KeyAction, KeyModifiers, Modifiers, MouseButton, MouseEvent, MousePixels, PhysicalKeyEvent,
};
use libghostty_vt::key::{KittyKeyFlags, Mods};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyKeyboardFlags(pub(crate) KittyKeyFlags);

impl Default for KittyKeyboardFlags {
    fn default() -> Self {
        Self(KittyKeyFlags::DISABLED)
    }
}

impl KittyKeyboardFlags {
    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub fn report_event_types(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_EVENTS)
    }

    pub fn report_all_keys(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_ALL)
    }

    pub fn disambiguate(self) -> bool {
        self.0.contains(KittyKeyFlags::DISAMBIGUATE)
    }

    pub fn report_associated_text(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_ASSOCIATED)
    }
}

pub(crate) fn native_mods(mods: KeyModifiers) -> Mods {
    // Side bits are only meaningful with their modifier, so never send one alone.
    [
        (mods.shift, Mods::SHIFT),
        (mods.alt, Mods::ALT),
        (mods.ctrl, Mods::CTRL),
        (mods.super_key, Mods::SUPER),
        (mods.caps_lock, Mods::CAPS_LOCK),
        (mods.num_lock, Mods::NUM_LOCK),
        (mods.shift && mods.right_shift, Mods::SHIFT_SIDE),
        (mods.alt && mods.right_alt, Mods::ALT_SIDE),
        (mods.ctrl && mods.right_ctrl, Mods::CTRL_SIDE),
        (mods.super_key && mods.right_super, Mods::SUPER_SIDE),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .fold(Mods::empty(), |mods, (_, bit)| mods | bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_bits_require_their_modifier() {
        let right_only = KeyModifiers {
            right_shift: true,
            right_alt: true,
            right_ctrl: true,
            right_super: true,
            ..KeyModifiers::default()
        };
        assert_eq!(native_mods(right_only), Mods::empty());
        let right_ctrl = KeyModifiers {
            ctrl: true,
            right_ctrl: true,
            caps_lock: true,
            ..KeyModifiers::default()
        };
        assert_eq!(
            native_mods(right_ctrl),
            Mods::CTRL | Mods::CTRL_SIDE | Mods::CAPS_LOCK
        );
    }
}
