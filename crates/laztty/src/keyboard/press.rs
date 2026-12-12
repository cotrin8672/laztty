use super::physical::{filter_alt_graph, key_text, physical_key, single_printable, terminal_key};
use laztty_core::{Key, KeyAction, KeyModifiers, Modifiers, PhysicalKey, PhysicalKeyEvent};
use laztty_session::PaneId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use winit::{
    event::KeyEvent,
    keyboard::{Key as WinitKey, KeyCode, PhysicalKey as WinitPhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement, scancode::PhysicalKeyExtScancode,
    },
};

/// Winit can publish a textless key before its translated CHAR and omits
/// native repeat counts. Store the native annotations until the batch is ready.
pub(super) struct PendingKey {
    pub(super) event: Option<KeyEvent>,
    pub(super) vk: u16,
    pub(super) scan: u8,
    pub(super) raw_scan: u8,
    pub(super) repeats: usize,
    pub(super) system_text: bool,
    pub(super) mods: Modifiers,
    pub(super) physical_mods: KeyModifiers,
    pub(super) composing: bool,
    pub(super) units: Vec<u16>,
    pub(super) active: bool,
    pub(super) foreign_text: bool,
    pub(super) wait_text: bool,
}

pub(crate) struct KeyPress {
    pub(super) event: Option<KeyEvent>,
    pub vk: u16,
    pub mods: Modifiers,
    pub repeats: usize,
    pub(super) repeat: bool,
    pub system_text: bool,
    pub(super) scan: u32,
    pub(super) original_vk: u16,
    pub(super) raw_scan: u8,
    pub(super) physical_mods: KeyModifiers,
    pub(super) composing: bool,
    pub(super) late_text: Option<String>,
}

impl KeyPress {
    pub(super) fn prepare(key: PendingKey) -> Option<Self> {
        let event = key.event?;
        let late_text = (key.wait_text || key.foreign_text).then(|| {
            char::decode_utf16(key.units)
                .filter_map(Result::ok)
                .collect()
        });
        let scan = event.physical_key.to_scancode().unwrap_or(0);
        // SAFETY: `MapVirtualKeyW` takes only value arguments.
        let vk = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } as u16;
        let vk = match vk {
            VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
            VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
            VK_LMENU | VK_RMENU => VK_MENU,
            0 => key.vk,
            vk => vk,
        };
        Some(Self {
            repeat: event.repeat,
            event: Some(event),
            vk,
            mods: key.mods,
            repeats: key.repeats,
            system_text: key.system_text,
            scan,
            original_vk: key.vk,
            raw_scan: key.raw_scan,
            physical_mods: filter_alt_graph(key.physical_mods, key.mods),
            composing: key.composing,
            late_text,
        })
    }

    pub(super) fn identity(&self) -> WinitPhysicalKey {
        self.event
            .as_ref()
            .map_or(WinitPhysicalKey::Code(KeyCode::F4), |event| {
                event.physical_key
            })
    }

    pub fn repeat(&self) -> bool {
        self.repeat
    }

    pub fn is_system_f4(&self) -> bool {
        self.event.is_none()
    }

    pub fn shortcut_modifiers(&self) -> KeyModifiers {
        KeyModifiers {
            super_key: self.physical_mods.super_key,
            ..self.mods.into()
        }
    }

    pub fn text(&self) -> Option<&str> {
        self.late_text.as_deref().or_else(|| {
            let event = self.event.as_ref()?;
            event.text_with_all_modifiers().or(event.text.as_deref())
        })
    }

    pub fn legacy_key(&self, composing: bool) -> Option<Key> {
        let Some(event) = &self.event else {
            return Some(Key::Function(4));
        };
        terminal_key(
            &event.logical_key,
            self.vk,
            self.original_vk,
            self.raw_scan,
            self.mods,
            composing,
        )
    }

    /// Whether an interrupt shortcut on this key must report the Ctrl+C chord
    /// instead of the key itself.
    pub fn remaps_interrupt(&self) -> bool {
        self.vk != u16::from(b'C')
            || !self.mods.ctrl
            || self.mods.alt
            || self.shortcut_modifiers().super_key
    }

    pub fn physical(&self, remapped_interrupt: bool) -> PhysicalKeyEvent<'_> {
        let action = if self.repeat() {
            KeyAction::Repeat
        } else {
            KeyAction::Press
        };
        let modifiers = self.physical_mods;
        if remapped_interrupt {
            return PhysicalKeyEvent {
                key: PhysicalKey::C,
                action,
                modifiers: KeyModifiers {
                    ctrl: true,
                    caps_lock: modifiers.caps_lock,
                    num_lock: modifiers.num_lock,
                    ..Default::default()
                },
                unshifted: Some('c'),
                ..Default::default()
            };
        }
        let event = self.event.as_ref();
        let text = event.and_then(|event| key_text(event, self.late_text.as_deref()));
        PhysicalKeyEvent {
            key: event.map_or(PhysicalKey::F4, |event| {
                physical_key(self.identity(), &event.logical_key)
            }),
            action,
            modifiers,
            consumed_modifiers: KeyModifiers {
                shift: modifiers.shift && text.is_some(),
                ..Default::default()
            },
            unshifted: event.and_then(|event| {
                event
                    .key_without_modifiers()
                    .to_text()
                    .and_then(single_printable)
            }),
            text,
            composing: self.composing
                || event.is_some_and(|event| matches!(event.logical_key, WinitKey::Dead(_))),
        }
    }
}

pub(crate) struct HeldKey {
    pub pane: PaneId,
    pub(super) key: PhysicalKey,
    pub(super) unshifted: Option<char>,
    pub(super) text: Option<String>,
    pub(super) report_release: bool,
    pub(super) interrupt: bool,
}

impl HeldKey {
    pub fn interrupt(&self) -> bool {
        self.interrupt
    }

    pub fn retarget(&self, event: &mut PhysicalKeyEvent<'_>) -> PaneId {
        event.key = self.key;
        event.unshifted = self.unshifted;
        self.pane
    }

    pub fn release(&self, modifiers: KeyModifiers) -> PhysicalKeyEvent<'_> {
        PhysicalKeyEvent {
            key: self.key,
            action: KeyAction::Release,
            modifiers,
            unshifted: self.unshifted,
            text: self.text.as_deref(),
            ..Default::default()
        }
    }
}

pub(crate) fn append_text(output: &mut String, text: &str, repeats: usize, alt: bool) {
    for c in text.chars() {
        for _ in 0..repeats {
            if alt {
                output.push('\x1b');
            }
            output.push(c);
        }
    }
}

pub(crate) fn uses_ime_commit(text: &str, alt: bool) -> bool {
    !alt && !text.chars().any(char::is_control)
}

pub(super) fn should_wait_for_text(
    scan: u8,
    printable: bool,
    mods: Modifiers,
    is_dead: bool,
    has_text: bool,
    skip_late_text: bool,
) -> bool {
    !skip_late_text && scan != 0 && printable && (!mods.ctrl || mods.alt) && !is_dead && !has_text
}
