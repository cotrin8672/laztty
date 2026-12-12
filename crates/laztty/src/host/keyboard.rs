use super::*;
use crate::{
    config::Shortcut,
    keyboard::{
        KeyPress, KeyRoute, KeyboardEvent, NativeInput, ShortcutDecision, append_text,
        finish_shortcut_step, is_window_close_chord, uses_ime_commit,
    },
};
use laztty_core::KeyModifiers;
use winit::event::{Ime, KeyEvent};

mod kitty;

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
        self.overlay.is_active()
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
        if self.overlay.is_copy_mode() {
            for c in text.chars() {
                self.copy_character(c, repeats);
            }
        } else if let Some(search) = self.overlay.search_mut() {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control())
                .flat_map(|c| std::iter::repeat_n(c, repeats))
                .collect();
            crate::search::append(search, &text);
            self.invalidate();
        } else if let Some(palette) = self.overlay.palette_mut() {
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
                self.overlay.close_palette();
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
        if self.overlay.consume_copy_exit_repeat(vk, repeat) {
            return Ok(KeyRoute::Consumed);
        }
        if self.overlay.is_copy_mode() && !(vk == VK_F4 && mods.alt) {
            return Ok(if self.copy_key(vk, key.mods, repeats) {
                KeyRoute::Consumed
            } else {
                KeyRoute::Forward
            });
        }
        if self.overlay.search().is_some() {
            if self.keyboard.composing {
                return Ok(KeyRoute::Forward);
            }
            let ctrl = mods.ctrl && !mods.alt && !mods.super_key;
            if vk == VK_ESCAPE {
                if let Some(search) = self.overlay.take_search() {
                    self.session.end_search(search);
                }
                self.invalidate();
                return Ok(KeyRoute::Consumed);
            }
            if let Some(search) = self.overlay.search_mut() {
                match vk {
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
                    k if ctrl && k == u16::from(b'U') => {
                        search.set_query(String::new(), search.kind())
                    }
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
            }
            self.invalidate();
            return Ok(KeyRoute::Consumed);
        }
        if let Some(palette) = self.overlay.palette_mut() {
            if self.keyboard.composing {
                return Ok(KeyRoute::Forward);
            }
            let binding = self.options.keys.lookup(vk, mods);
            match vk {
                VK_ESCAPE => self.overlay.close_palette(),
                VK_RETURN => {
                    if let Some(action) = palette.action() {
                        self.overlay.close_palette();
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
                    self.overlay.close_palette()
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
        // Release the RefCell borrow before invoking any Lua key callback.
        let resolved =
            self.shortcuts
                .borrow_mut()
                .resolve_step(vk, mods, repeat, webview, Instant::now());
        let mut lua_error = None;
        let step = finish_shortcut_step(resolved, |index| {
            let pane = self.session.active_id();
            let vars = self
                .session
                .session(pane)
                .map(|session| session.user_vars())
                .unwrap_or_default();
            match self.options.shell_handlers.key(index, pane, &vars) {
                Ok(action) => action.map_or(Shortcut::Pass, Shortcut::Action),
                Err(error) => {
                    lua_error = Some(error);
                    Shortcut::Pass
                }
            }
        });
        if let Some(error) = lua_error {
            self.report_lua_error("Lua error", error);
        }
        if step.leader_changed {
            if step.cancel_composition {
                self.keyboard.cancel_composition(self.hwnd);
            }
            self.invalidate();
        }
        match step.decision {
            ShortcutDecision::CopyOrInterrupt => {
                return Ok(if self.copy() {
                    KeyRoute::Consumed
                } else {
                    KeyRoute::Interrupt
                });
            }
            ShortcutDecision::Action { action, from_lua } => {
                match self.perform(action) {
                    Err(error) if from_lua => self.report_lua_error("Lua key function", error),
                    result => result?,
                }
                return Ok(KeyRoute::Consumed);
            }
            ShortcutDecision::Route(KeyRoute::Consumed | KeyRoute::Interrupt) => {
                return Ok(KeyRoute::Consumed);
            }
            ShortcutDecision::Route(KeyRoute::Forward) => (),
        }
        if is_window_close_chord(vk, mods) {
            self.exit = true;
            return Ok(KeyRoute::Consumed);
        }
        Ok(KeyRoute::Forward)
    }
}
