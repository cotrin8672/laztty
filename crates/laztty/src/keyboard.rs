//! Ordered Windows keyboard and IME input for both window backends.
mod physical;

use self::physical::{filter_alt_graph, key_text, physical_key, single_printable, terminal_key};
pub(crate) use self::physical::{is_modifier, key_modifiers};
use crate::config::{Action, KeyMap, KeyTableActivation, PrintableShortcut, Shortcut};
use laztty_core::{
    Frame, Key, KeyAction, KeyModifiers, Modifiers, PhysicalKey, PhysicalKeyEvent, Rgb,
};
use laztty_session::PaneId;
use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    ops::Range,
    ptr::null_mut,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::Ime::{
            CPS_CANCEL, GCS_CURSORPOS, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
            ImmReleaseContext, NI_COMPOSITIONSTR,
        },
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN, WM_SYSCHAR, WM_SYSKEYDOWN, WM_UNICHAR},
    },
};
use winit::{
    event::{ElementState, Ime, KeyEvent},
    keyboard::{Key as WinitKey, KeyCode, PhysicalKey as WinitPhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement, scancode::PhysicalKeyExtScancode,
    },
};

pub(crate) struct Preedit {
    text: String,
    caret: usize,
    target: Option<Range<usize>>,
}

impl Preedit {
    pub(crate) fn paint(&self, frame: &mut Frame, color: Option<Rgb>) {
        let color = color.unwrap_or(frame.cursor_bg);
        frame.show_preedit_clause(&self.text, self.caret, self.target.clone(), color);
    }
}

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

/// Shared leader state read by the Windows message pump hook to skip
/// `TranslateMessage` while awaiting the next key after `<leader>`.
#[derive(Default)]
pub(crate) struct LeaderImeGate {
    hwnd: Cell<usize>,
    leader_deadline: Cell<Option<Instant>>,
    webview_focused: Cell<bool>,
    skipped_translation: Cell<bool>,
}

impl LeaderImeGate {
    pub(crate) fn bind(&self, hwnd: HWND) {
        self.hwnd.set(hwnd as usize);
    }

    pub(crate) fn sync(&self, leader_deadline: Option<Instant>, webview_focused: bool) {
        self.leader_deadline.set(leader_deadline);
        self.webview_focused.set(webview_focused);
    }

    pub(crate) fn should_bypass(&self, hwnd: HWND, message: u32, now: Instant) -> bool {
        self.hwnd.get() == hwnd as usize
            && matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN)
            && !self.webview_focused.get()
            && self.leader_deadline.get().is_some_and(|end| now < end)
    }

    pub(crate) fn mark_skipped(&self) {
        self.skipped_translation.set(true);
    }

    pub(crate) fn take_skipped(&self) -> bool {
        self.skipped_translation.replace(false)
    }

    pub(crate) fn clear_skipped(&self) {
        self.skipped_translation.set(false);
    }
}

pub(crate) fn cancel_ime_composition(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `hwnd` is live; any non-null `HIMC` is released with `ImmReleaseContext`.
    unsafe {
        let imc = ImmGetContext(hwnd);
        if !imc.is_null() {
            ImmNotifyIME(imc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            ImmReleaseContext(hwnd, imc);
        }
    }
}

enum Pending {
    Key(PendingKey),
    Release(WinitPhysicalKey, KeyModifiers),
    Text(String, usize, bool),
    ImeCommit(Option<PaneId>, String),
    SystemF4(KeyPress),
}

/// Winit can publish a textless key before its translated CHAR and omits
/// native repeat counts. Store the native annotations until the batch is ready.
struct PendingKey {
    event: Option<KeyEvent>,
    vk: u16,
    scan: u8,
    raw_scan: u8,
    repeats: usize,
    system_text: bool,
    mods: Modifiers,
    physical_mods: KeyModifiers,
    composing: bool,
    units: Vec<u16>,
    active: bool,
    foreign_text: bool,
    wait_text: bool,
}

pub(crate) enum KeyboardEvent {
    Key(KeyPress),
    Release(HeldKey, KeyModifiers),
    Text(String, usize, bool),
    ImeCommit(Option<PaneId>, String),
    SystemF4(KeyPress),
}

pub(crate) struct Keyboard {
    pending: VecDeque<Pending>,
    held: HashMap<WinitPhysicalKey, HeldKey>,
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
        let repeats = (lp as u16 as usize).max(1);
        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp as u16;
                self.clear_surrogate();
                for item in &mut self.pending {
                    if let Pending::Key(key) = item {
                        key.active = false;
                    }
                }
                let raw_scan = (lp >> 16) as u8;
                let scan = if raw_scan == 0 {
                    // SAFETY: `MapVirtualKeyW` takes only value arguments.
                    (unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) }) as u8
                } else {
                    raw_scan
                };
                self.suppressed_scans[usize::from(scan)] = false;
                // Winit suppresses system F4 presses. Keep the native key
                // available for mappings and for forwarding to the terminal.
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
                        system_text: false,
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
                    system_text: false,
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
                let scan = (lp >> 16) as u8;
                let unit = wp as u16;
                let alt = message == WM_SYSCHAR;
                if self.annotate_character(scan, unit, lp as u16 as usize, alt)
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

    fn annotate_character(&mut self, scan: u8, unit: u16, repeats: usize, alt: bool) -> bool {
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
        // The winit Windows builder can collect one key's late CHAR while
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
            key.system_text |= alt;
            return true;
        }
        false
    }

    pub fn push_key(&mut self, event: KeyEvent, mods: Modifiers, skip_late_text: bool) {
        // Rune's winit also exposes bare or delayed WM_CHAR as a key event.
        // The native message already supplied its text and repeat count.
        if event.physical_key
            == WinitPhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified)
            && matches!(
                event.key_without_modifiers(),
                WinitKey::Unidentified(winit::keyboard::NativeKey::Unidentified)
            )
            && matches!(event.logical_key, WinitKey::Character(_))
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
            matches!(event.logical_key, WinitKey::Dead(_)),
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
                system_text: mods.alt,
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
                    if let Some(held) = self
                        .held
                        .remove(&physical)
                        .filter(|held| held.report_release)
                    {
                        return Some(KeyboardEvent::Release(held, mods));
                    }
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

pub(crate) struct KeyPress {
    event: Option<KeyEvent>,
    pub vk: u16,
    pub mods: Modifiers,
    pub repeats: usize,
    repeat: bool,
    pub system_text: bool,
    scan: u32,
    original_vk: u16,
    raw_scan: u8,
    physical_mods: KeyModifiers,
    composing: bool,
    late_text: Option<String>,
}

impl KeyPress {
    fn prepare(key: PendingKey) -> Option<Self> {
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

    fn identity(&self) -> WinitPhysicalKey {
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
    key: PhysicalKey,
    unshifted: Option<char>,
    text: Option<String>,
    report_release: bool,
    interrupt: bool,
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

fn should_wait_for_text(
    scan: u8,
    printable: bool,
    mods: Modifiers,
    is_dead: bool,
    has_text: bool,
    skip_late_text: bool,
) -> bool {
    !skip_late_text && scan != 0 && printable && (!mods.ctrl || mods.alt) && !is_dead && !has_text
}

fn preedit(text: String, cursor: Option<(usize, usize)>, hwnd: HWND) -> Option<Preedit> {
    if text.is_empty() {
        return None;
    }
    let units = text.encode_utf16().count();
    let range = cursor.and_then(|(start, end)| {
        Some(text.get(..start)?.encode_utf16().count()..text.get(..end)?.encode_utf16().count())
    });
    let target = range.clone().filter(|r| !r.is_empty() && r.len() != units);
    // With a selected clause, winit's range doesn't include the separate
    // insertion caret. IMM reports it in UTF-16 units.
    let mut caret = range.map_or(units, |r| r.start);
    // SAFETY: `hwnd` is live; any non-null `HIMC` is released with `ImmReleaseContext`.
    unsafe {
        let imc = ImmGetContext(hwnd);
        if !imc.is_null() {
            let native = ImmGetCompositionStringW(imc, GCS_CURSORPOS, null_mut(), 0);
            if native >= 0 {
                caret = native as usize;
            }
            ImmReleaseContext(hwnd, imc);
        }
    }
    Some(Preedit {
        text,
        caret,
        target,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyRoute {
    Forward,
    Consumed,
    Interrupt,
}

pub(crate) struct ShortcutState {
    keys: KeyMap,
    pub(crate) leader_deadline: Option<Instant>,
    pub(crate) key_tables: Vec<KeyTableActivation>,
}

impl ShortcutState {
    pub(crate) fn new(keys: KeyMap) -> Self {
        Self {
            keys,
            leader_deadline: None,
            key_tables: Vec::new(),
        }
    }

    pub(crate) fn bind_webview(
        state: &std::rc::Rc<std::cell::RefCell<Self>>,
        view: &crate::webview::WebView,
    ) {
        let keys = state.borrow().printable_shortcuts();
        view.set_modal_shortcuts(&keys);
        let state = std::rc::Rc::clone(state);
        view.set_shortcuts(std::rc::Rc::new(move |vk, mods, repeat| {
            state.borrow_mut().resolve_webview(vk, mods, repeat)
        }));
    }

    pub(crate) fn resolve_webview(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
    ) -> (Shortcut, Option<Vec<PrintableShortcut>>) {
        let table_count = self.key_tables.len();
        let (shortcut, _) = self.resolve(vk, mods, repeat, true, Instant::now());
        let capture = (self.key_tables.len() != table_count).then(|| self.printable_shortcuts());
        (shortcut, capture)
    }

    pub(crate) fn printable_shortcuts(&self) -> Vec<PrintableShortcut> {
        self.keys.printable_shortcuts(&self.key_tables)
    }

    pub(crate) fn leader_is_active(&self, now: Instant) -> bool {
        self.leader_deadline.is_some_and(|end| now < end)
    }

    pub(crate) fn expire_leader(&mut self, now: Instant) -> bool {
        crate::input_state::take_due(&mut self.leader_deadline, now)
    }

    pub(crate) fn resolve(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> (Shortcut, bool) {
        let before = self.leader_deadline;
        self.expire_leader(now);
        let shortcut = match self.route(vk, mods, repeat, webview, now) {
            // A key function reads the terminal pane, which a focused page is
            // not. Direct bindings already pass to the page; a key after the
            // leader or in a key table stays captured like an unbound one.
            Shortcut::Action(Action::KeyCallback(_)) if webview => Shortcut::Consumed,
            shortcut => shortcut,
        };
        (shortcut, self.leader_deadline != before)
    }

    fn route(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> Shortcut {
        let vk = match vk {
            VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
            VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
            VK_LMENU | VK_RMENU => VK_MENU,
            vk => vk,
        };
        let modifier = matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN);
        if !self.key_tables.is_empty() && modifier {
            return Shortcut::Consumed;
        }
        for index in (0..self.key_tables.len()).rev() {
            let table = &self.key_tables[index];
            let action = self.keys.table_lookup(&table.name, vk, mods).cloned();
            if table.one_shot {
                self.key_tables.remove(index);
            }
            if let Some(action) = action {
                return Shortcut::Action(action);
            }
        }
        let prefix = self.keys.leader_timeout(vk, mods);
        if prefix.is_some() && repeat {
            return Shortcut::Consumed;
        }
        if self.leader_is_active(now) {
            // A modifier may be pressed between the prefix and the bound key.
            if modifier {
                return Shortcut::Consumed;
            }
            self.leader_deadline = None;
            return self
                .keys
                .with_leader(vk, mods)
                .cloned()
                .map_or(Shortcut::Consumed, Shortcut::Action);
        }
        if let Some(timeout) = prefix {
            self.leader_deadline = Some(now + timeout);
            return Shortcut::Leader(timeout);
        }
        let action = if webview {
            self.keys.webview_lookup(vk, mods)
        } else {
            self.keys.lookup(vk, mods)
        };
        action.cloned().map_or(Shortcut::Pass, Shortcut::Action)
    }
}

pub(crate) enum ShortcutDecision {
    Action { action: Action, from_lua: bool },
    CopyOrInterrupt,
    Route(KeyRoute),
}

pub(crate) struct ShortcutStep {
    pub leader_changed: bool,
    pub cancel_composition: bool,
    pub decision: ShortcutDecision,
}

pub(crate) struct ResolvedShortcut {
    pub shortcut: Shortcut,
    pub leader_changed: bool,
    pub cancel_composition: bool,
}

impl ShortcutState {
    pub(crate) fn resolve_step(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> ResolvedShortcut {
        let (shortcut, leader_changed) = self.resolve(vk, mods, repeat, webview, now);
        let cancel_composition = leader_changed && !webview && self.leader_is_active(now);
        ResolvedShortcut {
            shortcut,
            leader_changed,
            cancel_composition,
        }
    }
}

pub(crate) fn finish_shortcut_step(
    resolved: ResolvedShortcut,
    key_callback: impl FnOnce(usize) -> Shortcut,
) -> ShortcutStep {
    let (shortcut, from_lua) = match resolved.shortcut {
        Shortcut::Action(Action::KeyCallback(index)) => (key_callback(index), true),
        shortcut => (shortcut, false),
    };
    let decision = match shortcut {
        Shortcut::Action(Action::CopyOrInterrupt) => ShortcutDecision::CopyOrInterrupt,
        Shortcut::Action(action) => ShortcutDecision::Action { action, from_lua },
        Shortcut::Consumed | Shortcut::Leader(_) => ShortcutDecision::Route(KeyRoute::Consumed),
        Shortcut::Pass => ShortcutDecision::Route(KeyRoute::Forward),
    };
    ShortcutStep {
        leader_changed: resolved.leader_changed,
        cancel_composition: resolved.cancel_composition,
        decision,
    }
}

pub(crate) fn prepare_shortcut_step(
    state: &mut ShortcutState,
    vk: u16,
    mods: KeyModifiers,
    repeat: bool,
    webview: bool,
    now: Instant,
    key_callback: impl FnOnce(usize) -> Shortcut,
) -> ShortcutStep {
    let resolved = state.resolve_step(vk, mods, repeat, webview, now);
    finish_shortcut_step(resolved, key_callback)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(keyboard: &mut Keyboard, message: u32, value: WPARAM, scan: u8, repeats: u16) {
        keyboard.push_native(
            NativeInput {
                message,
                wp: value,
                lp: ((scan as LPARAM) << 16) | repeats as LPARAM,
                physical_mods: KeyModifiers::default(),
            },
            Modifiers::default(),
            false,
        );
    }

    #[test]
    fn standalone_surrogate_pair_is_delivered_before_a_following_physical_key() {
        let mut keyboard = Keyboard::default();
        native(&mut keyboard, WM_CHAR, 0xd83d, 0, 1);
        native(&mut keyboard, WM_CHAR, 0xde00, 0, 2);
        native(&mut keyboard, WM_KEYDOWN, WPARAM::from(VK_RETURN), 0x1c, 1);
        let Some(KeyboardEvent::Text(text, repeats, alt)) = keyboard.next(false) else {
            panic!("standalone text must precede the native key");
        };
        let mut output = String::new();
        append_text(&mut output, &text, repeats, alt);
        assert_eq!(output, "😀😀");
        assert!(keyboard.next(false).is_none());
    }

    #[test]
    fn alt_text_prefixes_each_repeated_unicode_scalar() {
        let mut output = String::new();
        append_text(&mut output, "A界💡", 2, true);
        assert_eq!(output, "\x1bA\x1bA\x1b界\x1b界\x1b💡\x1b💡");
    }

    #[test]
    fn a_translated_character_uses_its_native_scan_and_repeat_count() {
        let mut keyboard = Keyboard::default();
        native(&mut keyboard, WM_KEYDOWN, WPARAM::from(b'A'), 0x1e, 1);
        native(&mut keyboard, WM_KEYDOWN, WPARAM::from(b'B'), 0x30, 1);
        native(&mut keyboard, WM_CHAR, WPARAM::from(b'a'), 0x1e, 3);

        let Some(Pending::Key(first)) = keyboard.pending.front() else {
            panic!("first physical key");
        };
        assert_eq!(first.units, [u16::from(b'a')]);
        assert_eq!(first.repeats, 3);
        let Some(Pending::Key(second)) = keyboard.pending.back() else {
            panic!("second physical key");
        };
        assert!(second.foreign_text);
        assert!(second.units.is_empty());
    }

    #[test]
    fn system_f4_preserves_super_and_uses_the_native_alt_bit() {
        for alt in [false, true] {
            let mut keyboard = Keyboard::default();
            keyboard.push_native(
                NativeInput {
                    message: WM_SYSKEYDOWN,
                    wp: WPARAM::from(VK_F4),
                    lp: (LPARAM::from(alt) << 29) | 0x003e0002,
                    physical_mods: KeyModifiers {
                        super_key: true,
                        ..Default::default()
                    },
                },
                Modifiers::default(),
                false,
            );
            let Some(KeyboardEvent::SystemF4(key)) = keyboard.next(false) else {
                panic!("system F4 press");
            };
            assert_eq!(key.repeats, 2);
            let modifiers = KeyModifiers {
                alt,
                super_key: true,
                ..Default::default()
            };
            assert_eq!(key.shortcut_modifiers(), modifiers);
            assert_eq!(key.physical(false).modifiers, modifiers);
            assert_eq!(key.physical(false).key, PhysicalKey::F4);
            assert!(matches!(key.legacy_key(false), Some(Key::Function(4))));
        }
    }

    #[test]
    fn a_remapped_interrupt_reports_ctrl_c_and_keeps_its_meaning_while_held() {
        let mut keyboard = Keyboard::default();
        keyboard.push_native(
            NativeInput {
                message: WM_SYSKEYDOWN,
                wp: WPARAM::from(VK_F4),
                lp: (1 << 29) | 0x003e0001,
                physical_mods: KeyModifiers {
                    caps_lock: true,
                    ..Default::default()
                },
            },
            Modifiers::default(),
            false,
        );
        let Some(KeyboardEvent::SystemF4(key)) = keyboard.next(false) else {
            panic!("system F4 press");
        };
        assert!(key.remaps_interrupt());
        let physical = key.physical(true);
        assert_eq!(physical.key, PhysicalKey::C);
        assert_eq!(physical.action, KeyAction::Press);
        assert_eq!(
            physical.modifiers,
            KeyModifiers {
                ctrl: true,
                caps_lock: true,
                ..Default::default()
            }
        );
        assert_eq!(physical.text, None);

        keyboard.remember_interrupt(&key, 7, physical);
        let held = keyboard.held(&key).expect("held interrupt");
        assert!(held.interrupt());
        assert_eq!(held.pane, 7);
        keyboard.remember(&key, 8, key.physical(false), true);
        assert!(!keyboard.held(&key).expect("held key").interrupt());
    }

    #[test]
    fn an_ime_commit_remains_addressed_to_the_original_pane() {
        let mut keyboard = Keyboard::default();
        keyboard.push_ime(Ime::Enabled, null_mut(), Some(3));
        keyboard.push_ime(Ime::Commit("日本語".into()), null_mut(), Some(4));
        let Some(KeyboardEvent::ImeCommit(pane, text)) = keyboard.next(false) else {
            panic!("IME commit");
        };
        assert_eq!(pane, Some(3));
        assert_eq!(text, "日本語");
    }

    #[test]
    fn leader_ime_gate_bypasses_only_active_main_window_keydowns() {
        let gate = LeaderImeGate::default();
        let hwnd = std::ptr::without_provenance_mut(0x1234);
        let other = std::ptr::without_provenance_mut(0x5678);
        let now = Instant::now();
        let active = Some(now + std::time::Duration::from_secs(1));

        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));
        gate.bind(hwnd);
        gate.sync(active, false);

        assert!(gate.should_bypass(hwnd, WM_KEYDOWN, now));
        assert!(gate.should_bypass(hwnd, WM_SYSKEYDOWN, now));
        assert!(!gate.should_bypass(hwnd, WM_CHAR, now));
        assert!(!gate.should_bypass(other, WM_KEYDOWN, now));

        gate.sync(active, true);
        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));

        gate.sync(Some(now), false);
        assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));

        assert!(!gate.take_skipped());
        gate.mark_skipped();
        assert!(gate.take_skipped());
        assert!(!gate.take_skipped());
        gate.mark_skipped();
        gate.clear_skipped();
        assert!(!gate.take_skipped());
    }

    #[test]
    fn skipped_translation_never_waits_for_late_wm_char() {
        assert!(should_wait_for_text(
            0x24,
            true,
            Modifiers::default(),
            false,
            false,
            false
        ));
        assert!(!should_wait_for_text(
            0x24,
            true,
            Modifiers::default(),
            false,
            false,
            true
        ));
    }

    #[test]
    fn cancel_composition_clears_active_preedit_and_pane() {
        let mut keyboard = Keyboard::default();
        keyboard.push_ime(Ime::Enabled, null_mut(), Some(2));
        keyboard.push_ime(Ime::Preedit("ｊ".into(), Some((0, 1))), null_mut(), Some(2));
        assert!(keyboard.composing);
        assert!(keyboard.preedit.is_some());
        assert_eq!(keyboard.composition_pane, Some(2));

        keyboard.cancel_composition(null_mut());
        assert!(!keyboard.composing);
        assert!(keyboard.preedit.is_none());
        assert_eq!(keyboard.composition_pane, None);
    }

    #[test]
    fn leader_reports_repaint_transitions_and_expires_at_its_deadline() {
        let config = crate::config::evaluate(
            std::path::Path::new("leader.lua"),
            r#"local laztty = require 'laztty'
            laztty.keymap.set('<leader>x', laztty.action.send_string('used'))
            return {leader = {key = 'q', mods = 'CTRL', timeout_milliseconds = 1000}}"#,
        )
        .unwrap();
        let keys = KeyMap::new(config.keys, config.leader).unwrap();
        let mut state = ShortcutState::new(keys);
        let start = Instant::now();
        let timeout = std::time::Duration::from_millis(1000);
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        let plain = KeyModifiers::default();
        let prefix = u16::from(b'Q');
        let just_before = start + timeout - std::time::Duration::from_millis(1);
        let end = start + timeout;

        let (shortcut, repaint) = state.resolve(prefix, ctrl, false, false, start);
        assert!(matches!(shortcut, Shortcut::Leader(delay) if delay == timeout));
        assert!(repaint);
        assert_eq!(state.leader_deadline, Some(end));
        assert!(matches!(
            state.resolve(VK_SHIFT, plain, false, false, just_before),
            (Shortcut::Consumed, false)
        ));
        assert!(matches!(
            state.resolve(prefix, ctrl, true, false, just_before),
            (Shortcut::Consumed, false)
        ));
        assert!(state.leader_is_active(just_before));
        assert!(!state.expire_leader(just_before));
        assert!(state.expire_leader(end));
        assert!(!state.expire_leader(end));
        assert_eq!(state.leader_deadline, None);

        for (key, bound) in [(b'X', true), (b'Z', false)] {
            assert!(matches!(
                state.resolve(prefix, ctrl, false, false, end),
                (Shortcut::Leader(_), true)
            ));
            let (shortcut, repaint) = state.resolve(u16::from(key), plain, false, false, end);
            assert!(matches!(
                (shortcut, bound),
                (Shortcut::Action(Action::SendString(_)), true) | (Shortcut::Consumed, false)
            ));
            assert!(repaint);
            assert!(!state.leader_is_active(end));
            assert_eq!(state.leader_deadline, None);
        }
    }

    #[test]
    fn one_shot_webview_capture_expires_without_a_queued_action() {
        let config = crate::config::evaluate(
            std::path::Path::new("one-shot.lua"),
            r#"local laztty = require 'laztty'
            laztty.keymap.set('z', laztty.action.send_string('z'), { table = 'once' })
            return {leader = {key = 'F8'}}"#,
        )
        .unwrap();
        let keys = KeyMap::new_with_tables(config.keys, config.leader, config.key_tables).unwrap();
        let chord = PrintableShortcut {
            vk: u16::from(b'Z'),
            shift: false,
            super_key: false,
        };
        for (vk, repeated) in [(VK_F9, false), (VK_F8, true)] {
            let mut state = ShortcutState::new(keys.clone());
            state.key_tables.push(KeyTableActivation {
                name: "once".into(),
                one_shot: true,
            });
            assert!(state.printable_shortcuts().contains(&chord));
            let (outcome, capture) = state.resolve_webview(vk, KeyModifiers::default(), repeated);
            assert!(matches!(
                (outcome, repeated),
                (Shortcut::Pass, false) | (Shortcut::Consumed, true)
            ));
            assert!(!capture.expect("changed capture").contains(&chord));
            assert!(state.key_tables.is_empty());
        }
    }

    #[test]
    fn key_functions_reach_the_terminal_but_not_a_focused_page() {
        let config = crate::config::evaluate(
            std::path::Path::new("functions.lua"),
            r#"local laztty = require 'laztty'
            laztty.keymap.set('h', function() end)
            laztty.keymap.set('<leader>h', function() end)
            return {leader = {key = 'F8'}}"#,
        )
        .unwrap();
        let keys = KeyMap::new_with_tables(config.keys, config.leader, config.key_tables).unwrap();
        let mut state = ShortcutState::new(keys);
        let h = u16::from(b'H');
        let none = KeyModifiers::default();
        assert!(matches!(
            state.resolve(h, none, false, false, Instant::now()).0,
            Shortcut::Action(Action::KeyCallback(0))
        ));
        assert!(!state.printable_shortcuts().iter().any(|key| key.vk == h));
        assert!(matches!(
            state.resolve_webview(h, none, false).0,
            Shortcut::Pass
        ));
        assert!(matches!(
            state.resolve_webview(VK_F8, none, false).0,
            Shortcut::Leader(_)
        ));
        assert!(matches!(
            state.resolve_webview(h, none, false).0,
            Shortcut::Consumed
        ));
        assert_eq!(state.leader_deadline, None);
    }

    #[test]
    fn prepare_shortcut_step_tracks_leader_cancel_and_lua_origin() {
        let config = crate::config::evaluate(
            std::path::Path::new("prepare-step.lua"),
            r#"local laztty = require 'laztty'
            laztty.keymap.set('h', function() end)
            laztty.keymap.set('j', laztty.action.CopyOrInterrupt)
            laztty.keymap.set('m', laztty.action.send_string('direct'))
            return {leader = {key = 'F8'}}"#,
        )
        .unwrap();
        let keys = KeyMap::new_with_tables(config.keys, config.leader, config.key_tables).unwrap();
        let mut state = ShortcutState::new(keys);
        let none = KeyModifiers::default();
        let now = Instant::now();

        let webview_leader =
            prepare_shortcut_step(&mut state, VK_F8, none, false, true, now, |_| {
                Shortcut::Pass
            });
        assert!(webview_leader.leader_changed);
        assert!(!webview_leader.cancel_composition);
        state.expire_leader(now + std::time::Duration::from_secs(10));

        let leader = prepare_shortcut_step(&mut state, VK_F8, none, false, false, now, |_| {
            Shortcut::Pass
        });
        assert!(leader.leader_changed);
        assert!(leader.cancel_composition);
        assert!(matches!(
            leader.decision,
            ShortcutDecision::Route(KeyRoute::Consumed)
        ));

        state.expire_leader(now + std::time::Duration::from_secs(10));
        let from_callback =
            prepare_shortcut_step(&mut state, u16::from(b'H'), none, false, false, now, |_| {
                Shortcut::Action(Action::SendString("ok".into()))
            });
        assert!(matches!(
            from_callback.decision,
            ShortcutDecision::Action {
                action: Action::SendString(_),
                from_lua: true
            }
        ));

        let direct =
            prepare_shortcut_step(&mut state, u16::from(b'M'), none, false, false, now, |_| {
                Shortcut::Pass
            });
        assert!(matches!(
            direct.decision,
            ShortcutDecision::Action {
                action: Action::SendString(_),
                from_lua: false
            }
        ));

        let copy_int =
            prepare_shortcut_step(&mut state, u16::from(b'J'), none, false, false, now, |_| {
                Shortcut::Pass
            });
        assert!(matches!(
            copy_int.decision,
            ShortcutDecision::CopyOrInterrupt
        ));

        let pass =
            prepare_shortcut_step(&mut state, u16::from(b'K'), none, false, false, now, |_| {
                Shortcut::Pass
            });
        assert!(matches!(
            pass.decision,
            ShortcutDecision::Route(KeyRoute::Forward)
        ));
    }
}
