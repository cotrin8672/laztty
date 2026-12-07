use super::*;
use crate::{
    config::{KeyMap, KeyTableActivation, Shortcut},
    webview::WebView,
};
use laztty_core::KeyModifiers;
use std::ops::Range;
use winit::{
    event::{ElementState, KeyEvent},
    keyboard::{Key as WinitKey, NamedKey, PhysicalKey as WinitPhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement, scancode::PhysicalKeyExtScancode,
    },
};

mod kitty;
pub(super) use kitty::HeldKeys;

pub(super) struct Preedit {
    pub text: String,
    pub caret: usize,
    pub target: Option<Range<usize>>,
}

pub(super) enum PendingInput {
    Key(PendingKey),
    Release(WinitPhysicalKey, KeyModifiers),
    Text(String, usize, bool),
    ImeCommit(String),
    AltF4(Modifiers, usize, bool),
}

/// Keep platform annotations beside winit events. Winit omits native repeat
/// counts, and can publish a textless key before its queued translated CHAR.
/// CHAR scans let that exceptional case retain key order and physical identity.
pub(super) struct PendingKey {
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

#[derive(Clone, Copy)]
enum KeyRoute {
    Forward,
    Consumed,
    Interrupt,
}

pub(super) struct ShortcutState {
    keys: KeyMap,
    pub(super) leader_deadline: Option<Instant>,
    pub(super) key_tables: Vec<KeyTableActivation>,
}

impl ShortcutState {
    pub(super) fn new(keys: KeyMap) -> Self {
        Self {
            keys,
            leader_deadline: None,
            key_tables: Vec::new(),
        }
    }

    pub(super) fn bind_webview(state: &Rc<RefCell<Self>>, view: &WebView) {
        let keys = state.borrow().printable_shortcuts();
        view.set_modal_shortcuts(&keys);
        let state = Rc::clone(state);
        view.set_shortcuts(Rc::new(move |vk, mods, repeat| {
            state.borrow_mut().resolve(vk, mods, repeat, true)
        }));
    }

    pub(super) fn printable_shortcuts(&self) -> Vec<(u16, bool)> {
        self.keys.printable_shortcuts(&self.key_tables)
    }

    fn resolve(&mut self, vk: u16, mods: Modifiers, repeat: bool, webview: bool) -> Shortcut {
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
        let now = Instant::now();
        let prefix = self.keys.leader_timeout(vk, mods);
        if prefix.is_some() && repeat {
            return Shortcut::Consumed;
        }
        if self.leader_deadline.is_some_and(|end| now < end) {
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

impl Host {
    pub(super) fn native_keyboard(&mut self, id: u32, wp: WPARAM, lp: LPARAM) -> Result<()> {
        if self.webview_focused() {
            return Ok(());
        }
        match id {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let repeats = (lp as usize & 0xffff).max(1);
                // Winit deliberately excludes Alt+F4 from KeyboardInput.
                if id == WM_SYSKEYDOWN && wp as u16 == VK_F4 {
                    let mods = Modifiers {
                        alt: true,
                        ..self.modifiers
                    };
                    self.pending_input.push_back(PendingInput::AltF4(
                        mods,
                        repeats,
                        lp & (1 << 30) != 0,
                    ));
                } else {
                    self.legacy_surrogate = None;
                    for input in &mut self.pending_input {
                        if let PendingInput::Key(key) = input {
                            key.active = false;
                        }
                    }
                    let raw_scan = (lp >> 16) as u8;
                    let scan = if raw_scan == 0 {
                        (unsafe { MapVirtualKeyW(wp as u32, MAPVK_VK_TO_VSC_EX) }) as u8
                    } else {
                        raw_scan
                    };
                    self.suppressed_char_scans[usize::from(scan)] = false;
                    self.pending_input.push_back(PendingInput::Key(PendingKey {
                        event: None,
                        vk: wp as u16,
                        scan,
                        raw_scan,
                        repeats,
                        system_text: false,
                        mods: self.modifiers,
                        physical_mods: kitty::key_modifiers(),
                        composing: self.composing || wp as u16 == VK_PROCESSKEY,
                        units: Vec::new(),
                        active: true,
                        foreign_text: false,
                        wait_text: false,
                    }));
                }
                self.flush_keyboard(false)?;
            }
            WM_CHAR | WM_SYSCHAR => {
                let scan = (lp >> 16) as u8;
                if self.annotate_character(scan, wp as u16, lp, id == WM_SYSCHAR) {
                    return Ok(());
                }
                if !self.suppressed_char_scans[usize::from(scan)] {
                    // Winit ignores CHAR without a physical key. Decode only
                    // this legacy/automation compatibility path.
                    let unit = wp as u16;
                    if (0xd800..=0xdbff).contains(&unit) {
                        self.legacy_surrogate = Some(unit);
                    } else {
                        let character = if let Some(high) = self.legacy_surrogate.take() {
                            char::decode_utf16([high, unit]).find_map(|c| c.ok())
                        } else {
                            char::from_u32(u32::from(unit))
                        };
                        if let Some(c) = character {
                            self.queue_text(
                                c.to_string(),
                                (lp as usize & 0xffff).max(1),
                                id == WM_SYSCHAR,
                            )?;
                        }
                    }
                }
            }
            WM_UNICHAR => {
                self.legacy_surrogate = None;
                if let Some(c) = char::from_u32(wp as u32) {
                    self.queue_text(c.to_string(), (lp as usize & 0xffff).max(1), false)?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn annotate_character(&mut self, scan: u8, unit: u16, lp: LPARAM, alt: bool) -> bool {
        let matches_scan = |input: &PendingInput| {
            matches!(input,
            PendingInput::Key(key) if scan != 0 && key.scan == scan)
        };
        let index = self
            .pending_input
            .iter()
            .position(|input| {
                if let PendingInput::Key(key) = input
                    && scan != 0
                    && key.scan == scan
                {
                    key.units.is_empty()
                        || key
                            .units
                            .last()
                            .is_some_and(|u| (0xd800..=0xdbff).contains(u))
                } else {
                    false
                }
            })
            .or_else(|| self.pending_input.iter().rposition(matches_scan));
        // Winit's Windows builder can collect a previous key's late CHAR into
        // the current event. Use that current key's own annotations in that case.
        for (active_index, input) in self.pending_input.iter_mut().enumerate() {
            if let PendingInput::Key(key) = input
                && key.active
                && Some(active_index) != index
            {
                key.foreign_text = true;
            }
        }
        if let Some(index) = index
            && let PendingInput::Key(key) = &mut self.pending_input[index]
        {
            key.units.push(unit);
            key.repeats = key.repeats.max(lp as usize & 0xffff);
            key.system_text |= alt;
            return true;
        }
        false
    }

    pub(super) fn keyboard(&mut self, event: KeyEvent, synthetic: bool) -> Result<()> {
        if synthetic || self.webview_focused() {
            return Ok(());
        }
        if event.state == ElementState::Released {
            self.pending_input.push_back(PendingInput::Release(
                event.physical_key,
                kitty::filter_alt_graph(kitty::key_modifiers(), self.modifiers),
            ));
            return self.flush_keyboard(false);
        }
        let scan = event.physical_key.to_scancode().unwrap_or(0) as u8;
        let mods = self.modifiers;
        let printable = event
            .key_without_modifiers()
            .to_text()
            .is_some_and(|text| text.chars().any(|c| !c.is_control()));
        let late = scan != 0
            && printable
            && (!mods.ctrl || mods.alt)
            && !matches!(event.logical_key, WinitKey::Dead(_))
            && event.text_with_all_modifiers().is_none()
            && event.text.is_none();
        let index = self.pending_input.iter().position(|input|
            matches!(input, PendingInput::Key(key) if key.event.is_none() && key.scan == scan));
        if let Some(index) = index
            && let PendingInput::Key(key) = &mut self.pending_input[index]
        {
            key.mods = mods;
            key.active = false;
            key.wait_text = late || key.foreign_text;
            key.event = Some(event);
        } else {
            let vk = unsafe { MapVirtualKeyW(u32::from(scan), MAPVK_VSC_TO_VK_EX) } as u16;
            self.pending_input.push_back(PendingInput::Key(PendingKey {
                event: Some(event),
                vk,
                scan,
                raw_scan: scan,
                repeats: 1,
                system_text: mods.alt,
                mods,
                physical_mods: kitty::key_modifiers(),
                composing: self.composing || vk == VK_PROCESSKEY,
                units: Vec::new(),
                active: false,
                foreign_text: false,
                wait_text: late,
            }));
        }
        self.flush_keyboard(false)
    }

    fn queue_text(&mut self, text: String, repeats: usize, alt: bool) -> Result<()> {
        self.pending_input
            .push_back(PendingInput::Text(text, repeats, alt));
        self.flush_keyboard(false)
    }

    pub(super) fn flush_keyboard(&mut self, finish_batch: bool) -> Result<()> {
        while !self.exit
            && let Some(input) = self.pending_input.front()
        {
            if !finish_batch
                && matches!(input, PendingInput::Key(key)
                if key.event.is_none() || key.wait_text)
            {
                break;
            }
            match self.pending_input.pop_front().unwrap() {
                PendingInput::Key(key) => self.process_key(key)?,
                PendingInput::Release(physical, mods) => self.release_kitty_key(physical, mods)?,
                PendingInput::Text(text, repeats, alt) => {
                    if alt || text.chars().any(char::is_control) {
                        self.text(&text, repeats, alt)?;
                    } else {
                        self.commit_text(&text, repeats)?;
                    }
                }
                PendingInput::ImeCommit(text) => self.commit_text(&text, 1)?,
                PendingInput::AltF4(mods, repeats, repeat) => {
                    match self.key_action(VK_F4, mods, repeats, repeat)? {
                        KeyRoute::Forward => self.exit = true,
                        KeyRoute::Interrupt => self.interrupt()?,
                        KeyRoute::Consumed => (),
                    }
                }
            }
        }
        Ok(())
    }

    fn process_key(&mut self, key: PendingKey) -> Result<()> {
        let Some(event) = &key.event else {
            return Ok(());
        };
        if !event.repeat {
            self.held_kitty_keys.forget(event.physical_key);
        }
        let mods = key.mods;
        let repeats = key.repeats;
        let late_text = (key.wait_text || key.foreign_text).then(|| {
            char::decode_utf16(key.units.iter().copied())
                .filter_map(|c| c.ok())
                .collect::<String>()
        });
        let scan = event.physical_key.to_scancode().unwrap_or(0);
        let vk = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } as u16;
        let vk = match vk {
            VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
            VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
            VK_LMENU | VK_RMENU => VK_MENU,
            0 => key.vk,
            vk => vk,
        };
        let route = self.key_action(vk, mods, repeats, event.repeat)?;
        let text = late_text
            .as_deref()
            .or(event.text_with_all_modifiers().or(event.text.as_deref()));
        if matches!(route, KeyRoute::Consumed) {
            // TranslateMessage may append CHAR behind an already queued key-up.
            // Winit then emits the key first and ignores the later CHAR. Match
            // that physical scan without swallowing standalone scan-zero text.
            self.suppress_character(scan);
            return Ok(());
        }
        if self.local_keyboard_input() {
            if let Some(text) = text {
                self.text(text, repeats, key.system_text)?;
            }
            self.suppress_character(scan);
            return Ok(());
        }
        let interrupt = matches!(route, KeyRoute::Interrupt);
        let remapped_interrupt = interrupt && (vk != u16::from(b'C') || !mods.ctrl || mods.alt);
        if self.dispatch_kitty_key(&key, event, late_text.as_deref(), remapped_interrupt)? {
            self.suppress_character(scan);
            return Ok(());
        }
        if interrupt {
            self.suppress_character(scan);
            self.interrupt()?;
            return Ok(());
        }
        let terminal_key = match &event.logical_key {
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
            _ if mods.ctrl && !mods.alt && !self.composing && (0x41..=0x5a).contains(&vk) => {
                Some(Key::ControlLetter {
                    letter: key.vk as u8,
                    scan: key.raw_scan,
                })
            }
            _ => None,
        };
        if let Some(key) = terminal_key {
            self.suppress_character(scan);
            self.clear_selection();
            for _ in 0..repeats {
                self.session.key(key, mods)?;
            }
        } else if let Some(text) = text {
            // A key already consumed as a special key or shortcut never also
            // sends its textual representation.
            self.text(text, repeats, key.system_text)?;
        }
        Ok(())
    }

    fn local_keyboard_input(&self) -> bool {
        self.copy_mode || self.search.is_some() || self.command_palette.is_some()
    }

    fn suppress_character(&mut self, scan: u32) {
        if scan != 0 {
            self.suppressed_char_scans[(scan & 0xff) as usize] = true;
        }
    }

    pub(super) fn interrupt(&mut self) -> Result<()> {
        self.clear_selection();
        self.session.write(&[3])
    }

    fn commit_text(&mut self, text: &str, repeats: usize) -> Result<()> {
        if self.local_keyboard_input() || !self.session.kitty_keyboard_flags().report_all_keys() {
            return self.text(text, repeats, false);
        }
        if !text.is_empty() {
            self.clear_selection();
            for _ in 0..repeats {
                self.session.ime_commit(text)?;
            }
        }
        Ok(())
    }

    pub(super) fn text(&mut self, text: &str, repeats: usize, alt: bool) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if self.copy_mode {
            for c in text.chars() {
                self.copy_character(c, repeats);
            }
        } else if let Some(search) = &mut self.search {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control())
                .flat_map(|c| std::iter::repeat_n(c, repeats))
                .collect();
            crate::search::append(search, &text);
            self.invalidate();
        } else if let Some(palette) = &mut self.command_palette {
            let mut action = None;
            'characters: for c in text.chars().filter(|c| !c.is_control()) {
                for _ in 0..repeats {
                    action = palette.input_char(c, self.cells);
                    if action.is_some() {
                        break 'characters;
                    }
                }
            }
            if let Some(action) = action {
                self.command_palette = None;
                self.perform(action)?;
            }
            self.invalidate();
        } else {
            let mut output = String::new();
            for c in text.chars() {
                for _ in 0..repeats {
                    if alt {
                        output.push('\x1b');
                    }
                    output.push(c);
                }
            }
            self.clear_selection();
            self.session.text(&output)?;
        }
        Ok(())
    }

    pub(super) fn ime(&mut self, event: Ime) -> Result<()> {
        if self.webview_focused() {
            return Ok(());
        }
        match event {
            Ime::Enabled => {
                self.composing = true;
                self.preedit = None;
            }
            Ime::Disabled => {
                self.composing = false;
                self.preedit = None;
            }
            Ime::Commit(text) => {
                self.preedit = None;
                self.pending_input.push_back(PendingInput::ImeCommit(text));
                self.flush_keyboard(false)?;
            }
            Ime::Preedit(text, cursor) => {
                let units = text.encode_utf16().count();
                let range = cursor.and_then(|(start, end)| {
                    Some(
                        text.get(..start)?.encode_utf16().count()
                            ..text.get(..end)?.encode_utf16().count(),
                    )
                });
                let target = range.clone().filter(|r| !r.is_empty() && r.len() != units);
                // The public range is a selected clause when one exists, so it
                // cannot also expose the independent UTF-16 insertion caret.
                let mut caret = range.map_or(units, |r| r.start);
                unsafe {
                    let imc = ImmGetContext(self.hwnd);
                    if !imc.is_null() {
                        let native = ImmGetCompositionStringW(imc, GCS_CURSORPOS, null_mut(), 0);
                        if native >= 0 {
                            caret = native as usize;
                        }
                        ImmReleaseContext(self.hwnd, imc);
                    }
                }
                self.preedit = (!text.is_empty()).then_some(Preedit {
                    text,
                    caret,
                    target,
                });
            }
        }
        self.invalidate();
        Ok(())
    }

    fn key_action(
        &mut self,
        vk: u16,
        mods: Modifiers,
        repeats: usize,
        repeat: bool,
    ) -> Result<KeyRoute> {
        if !repeat {
            self.copy_exit_key = None;
        } else if self.copy_exit_key == Some(vk) {
            return Ok(KeyRoute::Consumed);
        }
        if self.copy_mode && !(vk == VK_F4 && mods.alt) {
            return Ok(if self.copy_key(vk, mods, repeats) {
                KeyRoute::Consumed
            } else {
                KeyRoute::Forward
            });
        }
        if let Some(search) = &mut self.search {
            if self.composing {
                return Ok(KeyRoute::Forward);
            }
            let ctrl = mods.ctrl && !mods.alt;
            match vk {
                VK_ESCAPE => self.session.end_search(self.search.take().unwrap()),
                VK_BACK => crate::search::backspace(search, repeats),
                VK_UP | VK_RETURN => self.session.search_step(search, false, false),
                VK_DOWN => self.session.search_step(search, true, false),
                VK_PRIOR | VK_NEXT => self.session.search_step(search, vk == VK_NEXT, true),
                k if ctrl && (k == u16::from(b'N') || k == u16::from(b'P')) => self
                    .session
                    .search_step(search, k == u16::from(b'N'), false),
                k if ctrl && k == u16::from(b'R') => {
                    search.set_query(search.query().to_owned(), search.kind().next())
                }
                k if ctrl && k == u16::from(b'U') => search.set_query(String::new(), search.kind()),
                _ if matches!(
                    self.options.keys.lookup(vk, mods),
                    Some(Action::CopyTo | Action::CopyOrInterrupt)
                ) =>
                {
                    if let Some(text) = self.session.search_match_text(search) {
                        set_clipboard(self.notifications.clipboard_hwnd(self.hwnd), &text);
                    }
                }
                _ if matches!(self.options.keys.lookup(vk, mods), Some(Action::PasteFrom)) => {
                    if let Some(text) = get_clipboard(self.hwnd) {
                        crate::search::append(search, &text);
                    }
                }
                _ => return Ok(KeyRoute::Forward),
            }
            self.invalidate();
            return Ok(KeyRoute::Consumed);
        }
        if let Some(palette) = &mut self.command_palette {
            if self.composing {
                return Ok(KeyRoute::Forward);
            }
            let binding = self.options.keys.lookup(vk, mods);
            match vk {
                VK_ESCAPE => self.command_palette = None,
                VK_RETURN => {
                    if let Some(action) = palette.action() {
                        self.command_palette = None;
                        self.perform(action)?;
                    }
                }
                VK_BACK => {
                    for _ in 0..repeats {
                        palette.backspace();
                    }
                }
                VK_UP => palette.move_by(-(repeats as isize)),
                VK_DOWN => palette.move_by(repeats as isize),
                k if palette.is_launcher()
                    && mods.ctrl
                    && !mods.alt
                    && matches!(k, 0x50 | 0x4b) =>
                {
                    palette.move_by(-(repeats as isize))
                }
                k if palette.is_launcher()
                    && mods.ctrl
                    && !mods.alt
                    && matches!(k, 0x4e | 0x4a) =>
                {
                    palette.move_by(repeats as isize)
                }
                VK_HOME => palette.move_by(isize::MIN),
                VK_END => palette.move_by(isize::MAX),
                VK_PRIOR => palette.move_by(-(self.cells.1 as isize)),
                VK_NEXT => palette.move_by(self.cells.1 as isize),
                _ if matches!(
                    binding,
                    Some(Action::ActivateCommandPalette | Action::ShowLauncher)
                ) =>
                {
                    self.command_palette = None
                }
                _ if matches!(binding, Some(Action::PasteFrom)) => {
                    if let Some(s) = get_clipboard(self.hwnd) {
                        palette.type_text(&s);
                    }
                }
                _ => return Ok(KeyRoute::Forward),
            }
            self.invalidate();
            return Ok(KeyRoute::Consumed);
        }
        let shortcut = self.shortcuts.borrow_mut().resolve(vk, mods, repeat, false);
        match shortcut {
            Shortcut::Action(Action::CopyOrInterrupt) => {
                return Ok(if self.copy() {
                    KeyRoute::Consumed
                } else {
                    KeyRoute::Interrupt
                });
            }
            Shortcut::Action(action) => {
                self.perform(action)?;
                return Ok(KeyRoute::Consumed);
            }
            Shortcut::Consumed | Shortcut::Leader(_) => return Ok(KeyRoute::Consumed),
            Shortcut::Pass => (),
        }
        if vk == VK_F4 && mods.alt {
            self.exit = true;
            return Ok(KeyRoute::Consumed);
        }
        Ok(KeyRoute::Forward)
    }
}
