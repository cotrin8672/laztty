//! Ordered Windows keyboard and IME input for both window backends.
mod ime;
mod physical;
mod press;
mod replay;
mod shortcuts;
#[cfg(test)]
mod tests;

use self::ime::preedit;
pub(crate) use self::ime::{LeaderImeGate, Preedit, cancel_ime_composition};
use self::physical::filter_alt_graph;
pub(crate) use self::physical::{key_modifiers, message_scancode};
pub(crate) use self::press::{HeldKey, KeyPress, uses_ime_commit};

/// Whether a Rune keyboard event can be the physical keydown whose
/// `TranslateMessage` step was skipped. Releases and bare `WM_CHAR` events
/// (unidentified physical key) must not consume the gate.
pub(crate) fn takes_skipped_translation(event: &KeyEvent) -> bool {
    event.state == ElementState::Pressed
        && !matches!(event.physical_key, RunePhysicalKey::Unidentified(_))
}

/// Consume the matching skip marker for any real physical key press, even if
/// WebView focus changed before Rune delivered this event.
pub(crate) fn take_skipped_translation(gate: &LeaderImeGate, event: &KeyEvent) -> bool {
    use rune_window::platform::scancode::PhysicalKeyExtScancode;
    takes_skipped_translation(event)
        && event
            .physical_key
            .to_scancode()
            .is_some_and(|scan| gate.take_skipped(scan))
}
use self::press::{PendingKey, should_wait_for_text};
#[cfg(test)]
use self::shortcuts::prepare_shortcut_step;
pub(crate) use self::shortcuts::{
    DeferredKeys, KeyRoute, SavedEvent, ShortcutDecision, ShortcutState, finish_shortcut_step,
};
use laztty_session::PaneId;
use laztty_terminal_api::{KeyModifiers, Modifiers, PhysicalKeyEvent};
use rune_window::{
    event::{ElementState, Ime, KeyEvent},
    keyboard::{Key as RuneKey, PhysicalKey as RunePhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement, scancode::PhysicalKeyExtScancode,
    },
};
use std::collections::{HashMap, VecDeque};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN, WM_SYSCHAR, WM_SYSKEYDOWN, WM_UNICHAR},
    },
};

pub(crate) struct NativeInput {
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    physical_mods: KeyModifiers,
}

impl NativeInput {
    pub fn capture(message: u32, wp: WPARAM, lp: LPARAM) -> Option<Self> {
        let physical_mods = match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => key_modifiers(),
            WM_CHAR | WM_SYSCHAR | WM_UNICHAR => KeyModifiers::default(),
            _ => return None,
        };
        Some(Self {
            message,
            wp,
            lp,
            physical_mods,
        })
    }

    pub fn is_character(&self) -> bool {
        matches!(self.message, WM_CHAR | WM_SYSCHAR | WM_UNICHAR)
    }

    pub fn is_system_close(&self) -> bool {
        self.message == WM_SYSKEYDOWN
            && is_window_close_chord(self.wp as u16, self.system_modifiers())
    }

    fn system_modifiers(&self) -> KeyModifiers {
        KeyModifiers {
            alt: self.physical_mods.alt || self.lp & (1 << 29) != 0,
            ..self.physical_mods
        }
    }
}

pub(crate) fn is_window_close_chord(vk: u16, mods: KeyModifiers) -> bool {
    vk == VK_F4 && mods.alt && !mods.super_key
}

enum Pending {
    Key(PendingKey),
    Release(RunePhysicalKey, KeyModifiers),
    Text(String, usize, bool),
    ImeCommit(Option<PaneId>, String),
    SystemF4(KeyPress),
}

pub(crate) enum KeyboardEvent {
    Key(KeyPress),
    Release(RunePhysicalKey, KeyModifiers),
    Text(String, usize, bool),
    ImeCommit(Option<PaneId>, String),
    SystemF4(KeyPress),
}

pub(crate) struct Keyboard {
    pending: VecDeque<Pending>,
    held: HashMap<RunePhysicalKey, HeldKey>,
    surrogate: Option<u16>,
    suppressed_scans: [bool; 256],
    pub mods: Modifiers,
    pub composing: bool,
    pub preedit: Option<Preedit>,
    pub composition_pane: Option<PaneId>,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            pending: VecDeque::new(),
            held: HashMap::new(),
            surrogate: None,
            suppressed_scans: [false; 256],
            mods: Modifiers::default(),
            composing: false,
            preedit: None,
            composition_pane: None,
        }
    }
}

impl Keyboard {
    pub fn push_native(
        &mut self,
        input: NativeInput,
        mods: Modifiers,
        ignore_composing_text: bool,
    ) {
        let NativeInput {
            message,
            wp,
            lp,
            physical_mods,
        } = input;
        let repeats = (lp.cast_unsigned() as u16 as usize).max(1);
        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp as u16;
                self.clear_surrogate();
                for item in &mut self.pending {
                    if let Pending::Key(key) = item {
                        key.active = false;
                    }
                }
                let raw_scan = (lp >> 16).cast_unsigned() as u8;
                let scan = if raw_scan == 0 {
                    // SAFETY: `MapVirtualKeyW` takes only value arguments.
                    (unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) }) as u8
                } else {
                    raw_scan
                };
                self.suppressed_scans[usize::from(scan)] = false;
                // Capture system F4 before Rune so Alt+F4 stays available for
                // laztty mappings and forwarding to the terminal.
                if message == WM_SYSKEYDOWN && vk == VK_F4 {
                    let physical_mods = input.system_modifiers();
                    self.pending.push_back(Pending::SystemF4(KeyPress {
                        event: None,
                        vk,
                        mods: Modifiers {
                            alt: physical_mods.alt,
                            ..mods
                        },
                        repeats,
                        repeat: lp & (1 << 30) != 0,
                        scan: u32::from(scan),
                        original_vk: vk,
                        raw_scan,
                        physical_mods,
                        composing: self.composing,
                        late_text: None,
                    }));
                    return;
                }
                self.pending.push_back(Pending::Key(PendingKey {
                    event: None,
                    vk,
                    scan,
                    raw_scan,
                    repeats,
                    mods,
                    physical_mods,
                    composing: self.composing || vk == VK_PROCESSKEY,
                    units: Vec::new(),
                    active: true,
                    foreign_text: false,
                    wait_text: false,
                }));
            }
            WM_CHAR | WM_SYSCHAR => {
                let scan = (lp >> 16).cast_unsigned() as u8;
                let unit = wp as u16;
                let alt = message == WM_SYSCHAR;
                if self.annotate_character(scan, unit, lp.cast_unsigned() as u16 as usize)
                    || self.suppressed_scans[usize::from(scan)]
                    || (ignore_composing_text && self.composing)
                {
                    return;
                }
                // This queue owns text from CHAR without a physical key.
                if (0xd800..=0xdbff).contains(&unit) {
                    self.surrogate = Some(unit);
                    return;
                }
                let character = if let Some(high) = self.surrogate.take() {
                    char::decode_utf16([high, unit]).find_map(Result::ok)
                } else {
                    char::from_u32(u32::from(unit))
                };
                if let Some(c) = character {
                    self.pending
                        .push_back(Pending::Text(c.to_string(), repeats, alt));
                }
            }
            WM_UNICHAR if !ignore_composing_text || !self.composing => {
                self.clear_surrogate();
                if let Some(c) = char::from_u32(wp as u32) {
                    self.pending
                        .push_back(Pending::Text(c.to_string(), repeats, false));
                }
            }
            _ => (),
        }
    }

    fn annotate_character(&mut self, scan: u8, unit: u16, repeats: usize) -> bool {
        let same_scan =
            |item: &Pending| matches!(item, Pending::Key(key) if scan != 0 && key.scan == scan);
        let index = self
            .pending
            .iter()
            .position(|item| {
                matches!(item, Pending::Key(key) if same_scan(item)
                && key.units.last().is_none_or(|u| (0xd800..=0xdbff).contains(u)))
            })
            .or_else(|| self.pending.iter().rposition(same_scan));
        // The rune-window Windows builder can collect one key's late CHAR while
        // publishing a later key. Use the matching scan in that case.
        for (active_index, item) in self.pending.iter_mut().enumerate() {
            if let Pending::Key(key) = item
                && key.active
                && Some(active_index) != index
            {
                key.foreign_text = true;
            }
        }
        if let Some(index) = index
            && let Pending::Key(key) = &mut self.pending[index]
        {
            key.units.push(unit);
            key.repeats = key.repeats.max(repeats);
            return true;
        }
        false
    }

    pub fn push_key(&mut self, event: KeyEvent, mods: Modifiers, skip_late_text: bool) {
        // Rune window also exposes bare or delayed WM_CHAR as a key event.
        // The native message already supplied its text and repeat count.
        if event.physical_key
            == RunePhysicalKey::Unidentified(rune_window::keyboard::NativeKeyCode::Unidentified)
            && matches!(
                event.key_without_modifiers(),
                RuneKey::Unidentified(rune_window::keyboard::NativeKey::Unidentified)
            )
            && matches!(event.logical_key, RuneKey::Character(_))
        {
            return;
        }
        if event.state == ElementState::Released {
            self.pending.push_back(Pending::Release(
                event.physical_key,
                filter_alt_graph(key_modifiers(), mods),
            ));
            return;
        }
        let scan = event.physical_key.to_scancode().unwrap_or(0) as u8;
        let printable = event
            .key_without_modifiers()
            .to_text()
            .is_some_and(|text| text.chars().any(|c| !c.is_control()));
        let late = should_wait_for_text(
            scan,
            printable,
            mods,
            matches!(event.logical_key, RuneKey::Dead(_)),
            event.text_with_all_modifiers().is_some() || event.text.is_some(),
            skip_late_text,
        );
        if let Some(Pending::Key(key)) = self.pending.iter_mut().find(
            |item| matches!(item, Pending::Key(key) if key.event.is_none() && key.scan == scan),
        ) {
            key.mods = mods;
            key.active = false;
            key.wait_text = !skip_late_text && (late || key.foreign_text);
            key.event = Some(event);
        } else {
            // SAFETY: `MapVirtualKeyW` takes only value arguments.
            let vk = unsafe { MapVirtualKeyW(u32::from(scan), MAPVK_VSC_TO_VK_EX) } as u16;
            self.pending.push_back(Pending::Key(PendingKey {
                event: Some(event),
                vk,
                scan,
                raw_scan: scan,
                repeats: 1,
                mods,
                physical_mods: key_modifiers(),
                composing: self.composing || vk == VK_PROCESSKEY,
                units: Vec::new(),
                active: false,
                foreign_text: false,
                wait_text: late,
            }));
        }
    }

    pub fn next(&mut self, finish_batch: bool) -> Option<KeyboardEvent> {
        loop {
            if !finish_batch
                && matches!(self.pending.front(),
                Some(Pending::Key(key)) if key.event.is_none() || key.wait_text)
            {
                return None;
            }
            match self.pending.pop_front()? {
                Pending::Key(key) => {
                    let Some(key) = KeyPress::prepare(key) else {
                        continue;
                    };
                    if !key.repeat() {
                        self.held.remove(&key.identity());
                    }
                    return Some(KeyboardEvent::Key(key));
                }
                Pending::Release(physical, mods) => {
                    return Some(KeyboardEvent::Release(physical, mods));
                }
                Pending::Text(text, repeats, alt) => {
                    return Some(KeyboardEvent::Text(text, repeats, alt));
                }
                Pending::ImeCommit(pane, text) => {
                    return Some(KeyboardEvent::ImeCommit(pane, text));
                }
                Pending::SystemF4(key) => {
                    if !key.repeat() {
                        self.held.remove(&key.identity());
                    }
                    return Some(KeyboardEvent::SystemF4(key));
                }
            }
        }
    }

    pub fn suppress_character(&mut self, key: &KeyPress) {
        if key.scan != 0 {
            self.suppressed_scans[(key.scan & 0xff) as usize] = true;
        }
    }

    pub fn take_release(&mut self, key: RunePhysicalKey) -> Option<HeldKey> {
        self.held.remove(&key).filter(|held| held.report_release)
    }

    pub fn held(&self, key: &KeyPress) -> Option<&HeldKey> {
        self.held.get(&key.identity())
    }

    pub fn remember(
        &mut self,
        press: &KeyPress,
        pane: PaneId,
        key: PhysicalKeyEvent<'_>,
        report_release: bool,
    ) {
        self.hold(press, pane, key, report_release, false);
    }

    /// Hold a key whose shortcut sends the interrupt chord, so its repeats
    /// keep that meaning instead of resolving the shortcut again.
    pub fn remember_interrupt(
        &mut self,
        press: &KeyPress,
        pane: PaneId,
        key: PhysicalKeyEvent<'_>,
    ) {
        self.hold(press, pane, key, true, true);
    }

    fn hold(
        &mut self,
        press: &KeyPress,
        pane: PaneId,
        key: PhysicalKeyEvent<'_>,
        report_release: bool,
        interrupt: bool,
    ) {
        if !press.repeat() {
            self.held.insert(
                press.identity(),
                HeldKey {
                    pane,
                    key: key.key,
                    unshifted: key.unshifted,
                    text: key.text.filter(|_| report_release).map(str::to_owned),
                    report_release,
                    interrupt,
                },
            );
        }
    }

    pub fn release_all(&mut self) -> impl Iterator<Item = HeldKey> + use<> {
        std::mem::take(&mut self.held)
            .into_values()
            .filter(|held| held.report_release)
    }

    pub fn clear_surrogate(&mut self) {
        self.surrogate = None;
    }

    pub fn reset_composition(&mut self) {
        self.composing = false;
        self.composition_pane = None;
        self.preedit = None;
    }

    pub fn cancel_composition(&mut self, hwnd: HWND) {
        cancel_ime_composition(hwnd);
        self.reset_composition();
    }

    pub fn reset_focus(&mut self) {
        self.reset_composition();
        self.clear_surrogate();
        self.suppressed_scans.fill(false);
        self.mods = Modifiers::default();
    }

    pub fn push_ime(&mut self, event: Ime, hwnd: HWND, active: Option<PaneId>) {
        match event {
            Ime::Enabled => {
                self.composing = true;
                self.composition_pane = active;
                self.preedit = None;
            }
            Ime::Disabled => self.reset_composition(),
            Ime::Commit(text) => {
                self.preedit = None;
                self.pending
                    .push_back(Pending::ImeCommit(self.composition_pane.or(active), text));
            }
            Ime::Preedit(text, cursor) => self.preedit = preedit(text, cursor, hwnd),
        }
    }
}
