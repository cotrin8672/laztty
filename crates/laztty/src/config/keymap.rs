use super::Action;
use anyhow::{Context, Result, ensure};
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

type Chord = (u16, u8);
const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;
const SUPER: u8 = 8;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) keys: Vec<(String, u8)>,
    pub(super) lhs: String,
    pub(super) action: Action,
    pub(super) desc: Option<String>,
    #[serde(default)]
    pub(super) nowait: bool,
}

fn chord(key: &str, mask: u8) -> Result<Chord> {
    let vk = match key {
        "cr" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" => VK_ESCAPE,
        "bs" => VK_BACK,
        "del" => VK_DELETE,
        "insert" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        " " => VK_SPACE,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            u16::from(k.as_bytes()[0].to_ascii_uppercase())
        }
        k if k.starts_with('f') && k.len() > 1 => VK_F1 + k[1..].parse::<u16>()? - 1,
        k => {
            let mut utf16 = k.encode_utf16();
            let c = utf16.next().context("empty key")?;
            ensure!(
                utf16.next().is_none(),
                "key {k:?} cannot be produced by this keyboard layout"
            );
            // SAFETY: VkKeyScanW accepts a UTF-16 code unit, with no pointers.
            let scan = unsafe { VkKeyScanW(c) };
            ensure!(
                scan != -1,
                "key {k:?} cannot be produced by this keyboard layout"
            );
            let scan = scan.cast_unsigned();
            let flags = (scan >> 8) as u8;
            return Ok((
                scan & 255,
                mask | flags & 1 | ((flags & 2) << 1) | ((flags & 4) >> 1),
            ));
        }
    };
    Ok((vk, mask))
}

pub(crate) fn chord_pressed(vk: u16, mods: KeyModifiers) -> Chord {
    (
        vk,
        (u8::from(mods.shift) * SHIFT)
            | (u8::from(mods.alt) * ALT)
            | (u8::from(mods.ctrl) * CTRL)
            | (u8::from(mods.super_key) * SUPER),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrintableShortcut {
    pub vk: u16,
    pub shift: bool,
    pub super_key: bool,
}

pub(crate) fn direct_over_webview(action: &Action) -> bool {
    !matches!(
        action,
        Action::CopyTo | Action::CopyOrInterrupt | Action::PasteFrom | Action::KeyCallback(_)
    )
}
// Unlike the terminal, Chromium owns editing, IME and the default behavior of
// every trusted keystroke. Only reserve an explicit accelerator as a prefix.
pub(crate) fn page_prefix((vk, mask): Chord) -> bool {
    mask & (CTRL | ALT | SUPER) != 0 || matches!(vk, VK_F1..=VK_F24)
}

pub(crate) enum Shortcut {
    Pass,
    Consumed,
    Leader,
    Action(Action),
}

pub(super) const DEFAULT_TIMEOUT_MS: u32 = 1000;

#[derive(Clone)]
pub struct KeyMap {
    tables: HashMap<String, std::collections::BTreeMap<Vec<Chord>, Binding>>,
    pub(crate) timeout: std::time::Duration,
}
impl Default for KeyMap {
    fn default() -> Self {
        Self {
            timeout: std::time::Duration::from_millis(u64::from(DEFAULT_TIMEOUT_MS)),
            tables: HashMap::new(),
        }
    }
}
impl KeyMap {
    pub(super) fn compile(tables: HashMap<String, Vec<Binding>>, timeout: u32) -> Result<Self> {
        let mut map = Self {
            timeout: std::time::Duration::from_millis(u64::from(timeout)),
            ..Self::default()
        };
        for (name, bindings) in tables {
            let target = map.tables.entry(name).or_default();
            for binding in bindings {
                let sequence = binding
                    .keys
                    .iter()
                    .map(|(key, mask)| chord(key, *mask))
                    .collect::<Result<_>>()?;
                target.insert(sequence, binding);
            }
        }
        for binding in map.bindings() {
            if let Action::ActivateKeyTable(setting) = &binding.action {
                ensure!(
                    map.tables.contains_key(&setting.name),
                    "unknown key table {:?}",
                    setting.name
                );
            }
        }
        Ok(map)
    }

    pub(super) fn bindings(&self) -> impl Iterator<Item = &Binding> {
        self.tables.values().flat_map(|m| m.values())
    }
    pub(crate) fn matching(&self, mode: &str, keys: &[Chord]) -> (Option<&Action>, bool) {
        use std::ops::Bound::{Excluded, Unbounded};
        let Some(table) = self.tables.get(mode) else {
            return (None, false);
        };
        let exact_binding = table.get(keys);
        let exact = exact_binding.map(|binding| &binding.action);
        let longer = !exact_binding.is_some_and(|binding| binding.nowait)
            && table
                .range::<[Chord], _>((Excluded(keys), Unbounded))
                .next()
                .is_some_and(|(k, _)| k.starts_with(keys));
        (exact, longer)
    }
    pub fn lookup(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.table_lookup("n", vk, mods)
    }
    pub fn table_lookup(&self, name: &str, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.matching(name, &[chord_pressed(vk, mods)]).0
    }

    pub(crate) fn descriptions(&self) -> impl Iterator<Item = (&str, &str, &str, &Action)> {
        let mut rows: Vec<_> = self
            .tables
            .iter()
            .flat_map(|(mode, bindings)| {
                bindings.values().filter_map(move |b| {
                    Some((b.desc.as_deref()?, mode.as_str(), b.lhs.as_str(), &b.action))
                })
            })
            .collect();
        rows.sort_by_key(|(desc, mode, lhs, _)| (*desc, *mode, *lhs));
        rows.into_iter()
    }
    pub fn shortcut(&self, action: &Action) -> Option<String> {
        self.tables
            .get("n")?
            .iter()
            .filter(|(_, b)| &b.action == action)
            .min_by_key(|(keys, b)| (keys.len(), &b.lhs))
            .map(|(_, b)| b.lhs.clone())
    }
    pub(crate) fn printable_shortcuts(
        &self,
        active: &[KeyTableActivation],
    ) -> Vec<PrintableShortcut> {
        let modes = std::iter::once("n").chain(active.iter().map(|m| m.name.as_str()));
        let mut keys: Vec<_> = modes
            .filter_map(|mode| self.tables.get(mode).map(|m| (mode, m)))
            .flat_map(|(mode, m)| {
                m.iter().filter_map(move |(seq, b)| {
                    let &(vk, mask) = seq.first()?;
                    (matches!(vk, 0x30..=0x39 | 0x41..=0x5a | VK_SPACE | VK_OEM_PLUS | VK_OEM_MINUS | VK_ADD | VK_SUBTRACT | VK_NUMPAD0)
                        && mask & !(SHIFT | SUPER) == 0
                        && (if seq.len() == 1 { mode != "n" || direct_over_webview(&b.action) }
                            else { page_prefix((vk, mask)) && !m.contains_key(&seq[..1]) }))
                    .then_some(PrintableShortcut {
                        vk,
                        shift: mask & SHIFT != 0,
                        super_key: mask & SUPER != 0,
                    })
                })
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}
