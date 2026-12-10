use super::*;
use crate::{
    config::{KeyMap, KeyTableActivation, PrintableShortcut, Shortcut},
    keyboard::{
        KeyPress, KeyboardEvent, NativeInput, append_text, is_window_close_chord, uses_ime_commit,
    },
    webview::WebView,
};
use laztty_core::KeyModifiers;
use winit::event::{Ime, KeyEvent};

mod kitty;

#[derive(Clone, Copy)]
enum KeyRoute {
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

    pub(super) fn bind_webview(state: &Rc<RefCell<Self>>, view: &WebView) {
        let keys = state.borrow().printable_shortcuts();
        view.set_modal_shortcuts(&keys);
        let state = Rc::clone(state);
        view.set_shortcuts(Rc::new(move |vk, mods, repeat| {
            state.borrow_mut().resolve_webview(vk, mods, repeat)
        }));
    }

    fn resolve_webview(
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

    pub(super) fn printable_shortcuts(&self) -> Vec<PrintableShortcut> {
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

impl Host {
    pub(super) fn native_keyboard(&mut self, id: u32, wp: WPARAM, lp: LPARAM) -> Result<()> {
        if let Some(input) = NativeInput::capture(id, wp, lp)
            && (!self.webview_focused() || input.is_system_close())
        {
            self.keyboard.push_native(input, self.modifiers, false);
            self.flush_keyboard(false)?;
        }
        Ok(())
    }

    pub(super) fn keyboard(&mut self, event: KeyEvent, synthetic: bool) -> Result<()> {
        if !synthetic && !self.webview_focused() {
            let skip_late_text = self.ime_gate.take_skipped();
            self.keyboard
                .push_key(event, self.modifiers, skip_late_text);
            self.flush_keyboard(false)?;
        }
        Ok(())
    }

    pub(super) fn flush_keyboard(&mut self, finish_batch: bool) -> Result<()> {
        while !self.exit
            && let Some(input) = self.keyboard.next(finish_batch)
        {
            match input {
                KeyboardEvent::Key(key) => self.process_key(key)?,
                KeyboardEvent::SystemF4(key) => {
                    let mods = key.shortcut_modifiers();
                    if is_window_close_chord(VK_F4, mods) {
                        if matches!(
                            self.configured_key(VK_F4, mods, key.repeat())?,
                            KeyRoute::Interrupt
                        ) {
                            self.interrupt()?;
                        }
                        if self.webview_focused() {
                            self.refresh_webview_shortcuts();
                        }
                    } else {
                        self.process_key(key)?;
                    }
                }
                KeyboardEvent::Release(held, mods) => self.send_kitty_release(&held, mods)?,
                KeyboardEvent::Text(text, repeats, alt) => {
                    if uses_ime_commit(&text, alt) {
                        self.commit_text(&text, repeats)?;
                    } else {
                        self.text(&text, repeats, alt)?;
                    }
                }
                KeyboardEvent::ImeCommit(_, text) => self.commit_text(&text, 1)?,
            }
        }
        Ok(())
    }

    fn process_key(&mut self, key: KeyPress) -> Result<()> {
        let mods = key.mods;
        let route = self.key_action(&key)?;
        if matches!(route, KeyRoute::Consumed) {
            self.keyboard.suppress_character(&key);
            return Ok(());
        }
        if self.local_keyboard_input() {
            if let Some(text) = key.text() {
                self.text(text, key.repeats, key.system_text)?;
            }
            self.keyboard.suppress_character(&key);
            return Ok(());
        }
        let interrupt = matches!(route, KeyRoute::Interrupt);
        let remapped_interrupt = interrupt && key.remaps_interrupt();
        if self.dispatch_kitty_key(&key, remapped_interrupt)? {
            self.keyboard.suppress_character(&key);
            return Ok(());
        }
        if interrupt {
            self.keyboard.suppress_character(&key);
            self.interrupt()?;
            return Ok(());
        }
        if let Some(terminal_key) = key.legacy_key(self.keyboard.composing) {
            self.keyboard.suppress_character(&key);
            self.clear_selection();
            for _ in 0..key.repeats {
                self.session.key(terminal_key, mods)?;
            }
        } else if let Some(text) = key.text() {
            // A key already consumed as a special key or shortcut never also
            // sends its textual representation.
            self.text(text, key.repeats, key.system_text)?;
        }
        Ok(())
    }

    fn local_keyboard_input(&self) -> bool {
        self.copy_mode || self.search.is_some() || self.command_palette.is_some()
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
            append_text(&mut output, text, repeats, alt);
            self.clear_selection();
            self.session.text(&output)?;
        }
        Ok(())
    }

    pub(super) fn ime(&mut self, event: Ime) -> Result<()> {
        if !self.webview_focused() {
            if self.shortcuts.borrow().leader_is_active(Instant::now()) {
                if !matches!(event, Ime::Disabled) {
                    self.keyboard.cancel_composition(self.hwnd);
                }
                return Ok(());
            }
            let commits = matches!(&event, Ime::Commit(_));
            self.keyboard.push_ime(event, self.hwnd, None);
            if commits {
                self.flush_keyboard(false)?;
            }
            self.invalidate();
        }
        Ok(())
    }

    fn key_action(&mut self, key: &KeyPress) -> Result<KeyRoute> {
        let vk = key.vk;
        let mods = key.shortcut_modifiers();
        let repeats = key.repeats;
        let repeat = key.repeat();
        if key.is_system_f4() {
            // A native window shortcut also applies over terminal modal UI.
            return self.configured_key(vk, mods, repeat);
        }
        if !repeat {
            self.copy_exit_key = None;
        } else if self.copy_exit_key == Some(vk) {
            return Ok(KeyRoute::Consumed);
        }
        if self.copy_mode && !(vk == VK_F4 && mods.alt) {
            return Ok(if self.copy_key(vk, key.mods, repeats) {
                KeyRoute::Consumed
            } else {
                KeyRoute::Forward
            });
        }
        if let Some(search) = &mut self.search {
            if self.keyboard.composing {
                return Ok(KeyRoute::Forward);
            }
            let ctrl = mods.ctrl && !mods.alt && !mods.super_key;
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
            if self.keyboard.composing {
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
                    && !mods.super_key
                    && matches!(k, 0x50 | 0x4b) =>
                {
                    palette.move_by(-(repeats as isize))
                }
                k if palette.is_launcher()
                    && mods.ctrl
                    && !mods.alt
                    && !mods.super_key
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
        self.configured_key(vk, mods, repeat)
    }

    fn configured_key(&mut self, vk: u16, mods: KeyModifiers, repeat: bool) -> Result<KeyRoute> {
        let webview = self.webview_focused();
        let (shortcut, leader_changed) =
            self.shortcuts
                .borrow_mut()
                .resolve(vk, mods, repeat, webview, Instant::now());
        if leader_changed {
            if !webview && self.shortcuts.borrow().leader_is_active(Instant::now()) {
                self.keyboard.cancel_composition(self.hwnd);
            }
            self.invalidate();
        }
        let (shortcut, lua) = match shortcut {
            Shortcut::Action(Action::KeyCallback(index)) => (self.key_callback(index), true),
            shortcut => (shortcut, false),
        };
        match shortcut {
            Shortcut::Action(Action::CopyOrInterrupt) => {
                return Ok(if self.copy() {
                    KeyRoute::Consumed
                } else {
                    KeyRoute::Interrupt
                });
            }
            Shortcut::Action(action) => {
                match self.perform(action) {
                    Err(error) if lua => self.report_lua_error("Lua key function", error),
                    result => result?,
                }
                return Ok(KeyRoute::Consumed);
            }
            Shortcut::Consumed | Shortcut::Leader(_) => return Ok(KeyRoute::Consumed),
            Shortcut::Pass => (),
        }
        if is_window_close_chord(vk, mods) {
            self.exit = true;
            return Ok(KeyRoute::Consumed);
        }
        Ok(KeyRoute::Forward)
    }

    /// Runs a key function. A nil result or an error sends the key to the pane.
    fn key_callback(&mut self, index: usize) -> Shortcut {
        let pane = self.session.active_id();
        let vars = self
            .session
            .session(pane)
            .map(|session| session.user_vars())
            .unwrap_or_default();
        match self.options.shell_handlers.key(index, pane, &vars) {
            Ok(action) => action.map_or(Shortcut::Pass, Shortcut::Action),
            Err(error) => {
                self.report_lua_error("Lua error", error);
                Shortcut::Pass
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let timeout = Duration::from_millis(1000);
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        let plain = KeyModifiers::default();
        let prefix = u16::from(b'Q');
        let just_before = start + timeout - Duration::from_millis(1);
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
}
