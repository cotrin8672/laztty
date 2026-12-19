use super::Action;
use anyhow::{Context, Result, bail, ensure};
use laztty_terminal_api::KeyModifiers;
use serde::Deserialize;
use std::collections::HashMap;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KeyTableActivation {
    pub name: String,
    #[serde(default = "default_true")]
    pub one_shot: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub(super) key: String,
    #[serde(default)]
    pub(super) mods: String,
    pub(super) action: Action,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leader {
    key: String,
    #[serde(default)]
    mods: String,
    timeout_milliseconds: Option<u32>,
}

// Kitty's modifier bits. Lock state and modifier sides do not affect bindings.
const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;
const SUPER: u8 = 8;
pub(super) const HYPER: u8 = 16;
pub(super) const META: u8 = 32;
const LEADER: u8 = 64;
type Chord = (u16, u8);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrintableShortcut {
    pub vk: u16,
    pub shift: bool,
    pub super_key: bool,
}

pub(super) fn key_chords(name: &str, mods: &str) -> Result<Vec<Chord>> {
    let key = name.to_ascii_uppercase();
    let vk = match key.as_str() {
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => u16::from(s.as_bytes()[0]),
        "ENTER" => VK_RETURN,
        "TAB" => VK_TAB,
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "SPACE" => VK_SPACE,
        "INSERT" => VK_INSERT,
        "DELETE" => VK_DELETE,
        "HOME" => VK_HOME,
        "END" => VK_END,
        "BACKSPACE" => VK_BACK,
        "PAGEUP" => VK_PRIOR,
        "PAGEDOWN" => VK_NEXT,
        "UPARROW" | "UP" => VK_UP,
        "DOWNARROW" | "DOWN" => VK_DOWN,
        "LEFTARROW" | "LEFT" => VK_LEFT,
        "RIGHTARROW" | "RIGHT" => VK_RIGHT,
        "+" | "=" => VK_OEM_PLUS,
        "-" => VK_OEM_MINUS,
        "ADD" => VK_ADD,
        "SUBTRACT" => VK_SUBTRACT,
        "NUMPAD0" => VK_NUMPAD0,
        s if s.starts_with('F') => s[1..]
            .parse::<u16>()
            .ok()
            .filter(|n| (1..=24).contains(n))
            .map(|n| VK_F1 + n - 1)
            .with_context(|| format!("unsupported key {key:?}"))?,
        _ => bail!("unsupported key {key:?}"),
    };
    let mut mask = 0;
    for m in mods.split('|') {
        mask |= match m.trim().to_ascii_uppercase().as_str() {
            "" | "NONE" => 0,
            "SHIFT" => SHIFT,
            "ALT" | "M" => ALT,
            "CTRL" | "CONTROL" => CTRL,
            "SUPER" | "WIN" | "WINDOWS" => SUPER,
            "HYPER" => HYPER,
            "META" => META,
            "LEADER" => LEADER,
            _ => bail!("unsupported modifier {m:?}"),
        };
    }
    let mut chords = vec![(vk, mask)];
    match key.as_str() {
        "+" | "=" => {
            chords.extend([(VK_ADD, mask), (VK_OEM_PLUS, mask | SHIFT)]);
        }
        "-" => chords.push((VK_SUBTRACT, mask)),
        "0" => chords.push((VK_NUMPAD0, mask)),
        _ => (),
    }
    if matches!(key.as_str(), "+" | "-" | "=") {
        // SAFETY: `VkKeyScanW` accepts any UTF-16 code unit with no pointer arguments.
        let actual = unsafe { VkKeyScanW(u16::from(key.as_bytes()[0])) };
        if actual != -1 {
            // VkKeyScan flags are shift/control/alt in bits 8/9/10.
            let flags = (actual >> 8).cast_unsigned() as u8;
            let modifiers = (flags & 1) | ((flags & 2) << 1) | ((flags & 4) >> 1);
            chords.push((actual.cast_unsigned() & 255, mask | modifiers));
        }
    }
    Ok(chords)
}

fn modifier_mask(mods: KeyModifiers) -> u8 {
    (u8::from(mods.shift) * SHIFT)
        | (u8::from(mods.alt) * ALT)
        | (u8::from(mods.ctrl) * CTRL)
        | (u8::from(mods.super_key) * SUPER)
}

fn direct_over_webview(action: &Action) -> bool {
    // Let the focused page handle native clipboard shortcuts. Key callbacks
    // read the terminal pane, which a focused page is not.
    !matches!(
        action,
        Action::CopyTo | Action::CopyOrInterrupt | Action::PasteFrom | Action::KeyCallback(_)
    )
}

pub(crate) enum Shortcut {
    Pass,
    Consumed,
    Leader(std::time::Duration),
    Action(Action),
}

fn compile_bindings(bindings: Vec<Binding>, allow_leader: bool) -> Result<HashMap<Chord, Action>> {
    let mut map = HashMap::new();
    for binding in bindings {
        for chord in key_chords(&binding.key, &binding.mods)? {
            ensure!(
                allow_leader || chord.1 & LEADER == 0,
                "key table bindings cannot require LEADER"
            );
            if matches!(binding.action, Action::DisableDefaultAssignment) {
                map.remove(&chord);
            } else {
                map.insert(chord, binding.action.clone());
            }
        }
    }
    Ok(map)
}

#[derive(Clone, Default)]
pub struct KeyMap {
    pub(super) bindings: HashMap<Chord, Action>,
    pub(super) leader: Option<(Vec<Chord>, std::time::Duration)>,
    pub(super) tables: HashMap<String, HashMap<Chord, Action>>,
}

impl KeyMap {
    #[cfg(test)]
    pub fn new(bindings: Vec<Binding>, leader: Option<Leader>) -> Result<Self> {
        Self::new_with_tables(bindings, leader, HashMap::new())
    }

    pub fn new_with_tables(
        bindings: Vec<Binding>,
        leader: Option<Leader>,
        key_tables: HashMap<String, Vec<Binding>>,
    ) -> Result<Self> {
        let map = compile_bindings(bindings, true)?;
        let mut tables = HashMap::new();
        for (name, bindings) in key_tables {
            ensure!(!name.trim().is_empty(), "key table name cannot be empty");
            tables.insert(name, compile_bindings(bindings, false)?);
        }
        for action in map
            .values()
            .chain(tables.values().flat_map(|table| table.values()))
        {
            if let Action::ActivateKeyTable(setting) = action {
                ensure!(
                    tables.contains_key(&setting.name),
                    "unknown key table {:?}",
                    setting.name
                );
            }
        }
        let leader = leader
            .map(|setting| -> Result<_> {
                let chords = key_chords(&setting.key, &setting.mods)?;
                ensure!(
                    chords[0].1 & LEADER == 0,
                    "a leader key cannot itself require LEADER"
                );
                Ok((
                    chords,
                    std::time::Duration::from_millis(u64::from(
                        setting.timeout_milliseconds.unwrap_or(1000),
                    )),
                ))
            })
            .transpose()?;
        Ok(Self {
            bindings: map,
            leader,
            tables,
        })
    }

    pub fn leader_timeout(&self, vk: u16, mods: KeyModifiers) -> Option<std::time::Duration> {
        let (chords, timeout) = self.leader.as_ref()?;
        chords
            .contains(&(vk, modifier_mask(mods)))
            .then_some(*timeout)
    }

    pub fn with_leader(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.bindings.get(&(vk, modifier_mask(mods) | LEADER))
    }

    pub fn lookup(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.bindings.get(&(vk, modifier_mask(mods)))
    }

    pub fn table_lookup(&self, name: &str, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.tables.get(name)?.get(&(vk, modifier_mask(mods)))
    }

    pub(crate) fn webview_lookup(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.lookup(vk, mods)
            .filter(|action| direct_over_webview(action))
    }

    pub(crate) fn printable_shortcuts(
        &self,
        active: &[KeyTableActivation],
    ) -> Vec<PrintableShortcut> {
        let tables = active
            .iter()
            .filter_map(|table| self.tables.get(&table.name));
        let mut keys: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|(key, action)| direct_over_webview(action).then_some(key))
            .chain(self.leader.iter().flat_map(|(chords, _)| chords))
            .chain(tables.flat_map(HashMap::keys))
            .filter_map(|&(vk, modifiers)| {
                // Printable keys with Ctrl or Alt take the native accelerator path.
                (modifiers & !(SHIFT | SUPER) == 0
                    && matches!(
                        vk,
                        0x30..=0x39
                            | 0x41..=0x5a
                            | VK_SPACE
                            | VK_OEM_PLUS
                            | VK_OEM_MINUS
                            | VK_ADD
                            | VK_SUBTRACT
                            | VK_NUMPAD0
                    ))
                .then_some(PrintableShortcut {
                    vk,
                    shift: modifiers & SHIFT != 0,
                    super_key: modifiers & SUPER != 0,
                })
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    pub fn shortcut(&self, action: &Action) -> Option<String> {
        let &(vk, mask) = self
            .bindings
            .iter()
            .filter(|(_, value)| *value == action)
            .map(|(key, _)| key)
            .min_by_key(|&&(vk, mask)| {
                (
                    mask.count_ones(),
                    mask & CTRL == 0,
                    (VK_NUMPAD0..=VK_DIVIDE).contains(&vk),
                    vk,
                    mask,
                )
            })?;
        let key = Self::chord_label(vk, mask)?;
        if mask & LEADER != 0 {
            let &(prefix, modifiers) = self.leader.as_ref()?.0.first()?;
            return Some(format!("{}, {key}", Self::chord_label(prefix, modifiers)?));
        }
        Some(key)
    }

    fn chord_label(vk: u16, mask: u8) -> Option<String> {
        let mut name = [0; 64];
        // SAFETY: `MapVirtualKeyW` takes only value arguments.
        let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
        let extended = i32::from(scan >> 8 == 0xe0) << 24;
        // SAFETY: `name` is a 64-element UTF-16 buffer matching the length passed to `GetKeyNameTextW`.
        let len = unsafe {
            GetKeyNameTextW(
                ((scan as i32 & 0xff) << 16) | extended,
                name.as_mut_ptr(),
                name.len() as i32,
            )
        };
        let Ok(len) = usize::try_from(len) else {
            return None;
        };
        if len == 0 {
            return None;
        }
        let mut label = String::new();
        for (flag, prefix) in [
            (CTRL, "Ctrl+"),
            (ALT, "Alt+"),
            (SHIFT, "Shift+"),
            (SUPER, "Super+"),
            (HYPER, "Hyper+"),
            (META, "Meta+"),
        ] {
            if mask & flag != 0 {
                label.push_str(prefix);
            }
        }
        label.push_str(&String::from_utf16_lossy(&name[..len]));
        Some(label)
    }
}
