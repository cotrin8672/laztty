use super::dpi;
use super::{AttachedWindow, hwnd};
use crate::{
    clipboard::get as get_clipboard,
    config::{Action, KeyResult, Shortcut},
    keyboard::{
        DeferredKeys, HeldKey, KeyPress, KeyRoute, KeyboardEvent, NativeInput, SavedEvent,
        ShortcutDecision, finish_shortcut_step, is_window_close_chord, uses_ime_commit,
    },
    session_wire::{Command, Input, Physical},
    terminal_input::append_text,
};
use anyhow::{Result, ensure};
use laztty_terminal_api::{Key, KeyAction, KeyModifiers, Modifiers};
use std::time::Instant;
use windows_sys::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::Input::KeyboardAndMouse::VK_F4,
    UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW, PostMessageW, WM_CLOSE,
    },
};
use winit::{
    event::{Ime, KeyEvent},
    keyboard::{ModifiersState, PhysicalKey},
    window::Fullscreen,
};

/// Only keys whose down event reached the current page may repeat or release there.
pub(super) type PageKeys = std::collections::HashMap<PhysicalKey, u16>;

/// The legacy form of a mapped interrupt, which writes ETX like Ctrl+C.
const INTERRUPT: Key = Key::ControlLetter {
    letter: b'C',
    scan: 0x2e,
};
const INTERRUPT_MODIFIERS: Modifiers = Modifiers {
    shift: false,
    alt: false,
    ctrl: true,
};

/// Apply a window-local sidebar request and report whether the grid needs a resize.
fn update_sidebar(renderer: &mut laztty_render::Renderer, action: Action, width: u32) -> bool {
    match action {
        Action::SetSidebarOpen(open) => {
            let open = open.unwrap_or_else(|| !renderer.sidebar_open());
            renderer.set_sidebar_open(open)
        }
        Action::AdjustSidebarWidth(columns) => renderer.adjust_sidebar(i32::from(columns), width),
        _ => unreachable!("only sidebar actions reach update_sidebar"),
    }
}

impl AttachedWindow {
    pub(super) fn set_modifiers(&mut self, state: ModifiersState) {
        self.super_pressed = state.super_key();
        self.keys.mods = Modifiers {
            shift: state.shift_key(),
            alt: state.alt_key(),
            ctrl: state.control_key(),
        };
        self.update_link();
    }

    pub(super) fn native_key_message(&mut self, id: u32, wp: WPARAM, lp: LPARAM) -> Result<()> {
        if let Some(input) = NativeInput::capture(id, wp, lp) {
            let character = input.is_character();
            self.keys.push_native(input, self.keys.mods, true);
            // Accumulate consecutive character messages for a single pipe
            // request. A physical key drains earlier text before its key event.
            if !character {
                self.flush_keyboard(false)?;
            }
        }
        Ok(())
    }

    pub(super) fn keyboard(&mut self, event: KeyEvent, synthetic: bool) -> Result<()> {
        if !synthetic {
            let skip_late_text = self.ime_gate.take_skipped();
            self.keys.push_key(event, self.keys.mods, skip_late_text);
            self.flush_keyboard(false)?;
        }
        Ok(())
    }

    pub(super) fn finish_keyboard_batch(&mut self) -> Result<()> {
        // A redraw can end a winit batch between a burst of key presses and
        // their translated characters. Keep the pending scan slots until the
        // normal message pump has delivered those characters in order.
        if self.webview_focused() && self.keys.waiting_for_key_data() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                MSG, PM_NOREMOVE, PeekMessageW, WM_CHAR, WM_SYSCHAR,
            };
            let window = hwnd(&self.window)?;
            let mut message = MSG::default();
            for id in [WM_CHAR, WM_SYSCHAR] {
                // SAFETY: live window on this thread and writable MSG storage.
                if unsafe { PeekMessageW(&mut message, window, id, id, PM_NOREMOVE) } != 0 {
                    return Ok(());
                }
            }
        }
        self.flush_keyboard(true)
    }

    pub(super) fn flush_keyboard(&mut self, finish_batch: bool) -> Result<()> {
        let mut text = String::new();
        let mut commit = false;
        while let Some(input) = self.keys.next(finish_batch) {
            if self.webview_focused() && !matches!(input, KeyboardEvent::SystemF4(_)) {
                self.page_keyboard(input)?;
                continue;
            }
            match input {
                KeyboardEvent::Text(chunk, repeats, _) if self.modal.has_palette() => {
                    self.palette_text(&chunk, repeats);
                }
                KeyboardEvent::Text(chunk, repeats, alt) => {
                    let next = uses_ime_commit(&chunk, alt);
                    if commit != next {
                        self.send_standalone_text(&mut text, commit);
                        commit = next;
                    }
                    append_text(&mut text, &chunk, repeats, alt);
                }
                KeyboardEvent::Key(key) => {
                    self.send_standalone_text(&mut text, commit);
                    self.process_key(key)?;
                }
                KeyboardEvent::Release(id, mods) => {
                    self.send_standalone_text(&mut text, commit);
                    self.key_released(id, mods);
                }
                KeyboardEvent::ImeCommit(pane, ime_text) => {
                    self.send_standalone_text(&mut text, commit);
                    if let Some(palette) = self.modal.palette_mut() {
                        // Like pasted/dropped text, a conversion isn't a launcher shortcut.
                        palette.type_text(&ime_text);
                        self.window.request_redraw();
                    } else if let Some(pane) = pane
                        && !ime_text.is_empty()
                        && !self.history_text(&ime_text, 1)
                    {
                        self.input_at(pane, Input::ImeCommit(ime_text));
                        self.blink.on_input(Instant::now());
                    }
                }
                KeyboardEvent::SystemF4(key) => {
                    self.send_standalone_text(&mut text, commit);
                    let mods = key.shortcut_modifiers();
                    // A held close chord is a mapped interrupt and repeats as one.
                    if !is_window_close_chord(VK_F4, mods) || self.keys.held(&key).is_some() {
                        self.process_key(key)?;
                        continue;
                    }
                    match self.resolve_shortcut(&key)? {
                        KeyRoute::Forward => (),
                        route => {
                            self.route_key(&key, route);
                            continue;
                        }
                    }
                    let handle = hwnd(&self.window)?;
                    ensure!(
                        // SAFETY: `handle` is the live window handle and `WM_CLOSE` carries no pointers.
                        (unsafe { PostMessageW(handle, WM_CLOSE, 0, 0) }) != 0,
                        "close attached window: {}",
                        std::io::Error::last_os_error()
                    );
                    break;
                }
            }
        }
        self.send_standalone_text(&mut text, commit);
        Ok(())
    }

    fn send_standalone_text(&mut self, text: &mut String, commit: bool) {
        if !text.is_empty() {
            let text = std::mem::take(text);
            if self.history_text(&text, 1) {
                return;
            }
            let input = if commit {
                Input::CommitCharacters(text)
            } else {
                Input::Text(text)
            };
            self.input(input);
            self.note_key_input();
        }
    }

    fn process_key(&mut self, key: KeyPress) -> Result<()> {
        if self.palette_key(&key)? || self.history_key(&key) {
            return Ok(());
        }
        if let Some(held) = self.keys.held(&key) {
            let (pane, interrupt) = (held.pane, held.interrupt());
            self.send_key(&key, pane, interrupt);
            return Ok(());
        }
        self.keys.suppress_character(&key);
        let route = self.resolve_shortcut(&key)?;
        self.route_key(&key, route);
        Ok(())
    }

    fn route_key(&mut self, key: &KeyPress, route: KeyRoute) {
        if matches!(route, KeyRoute::Consumed) || key.repeat() {
            return;
        }
        let Some(pane) = self.active_pane() else {
            return;
        };
        self.keys.clear_surrogate();
        self.send_key(key, pane, matches!(route, KeyRoute::Interrupt));
    }

    /// Send a key using the pane's keyboard protocol. A mapped interrupt
    /// reports Ctrl+C like direct launch and falls back to ETX in legacy input.
    fn send_key(&mut self, key: &KeyPress, pane: u64, interrupt: bool) {
        if self.scene.as_ref().is_some_and(|scene| {
            scene.suppress_press(pane, key.repeat(), self.client.selection_pending())
        }) {
            self.keys.suppress_character(key);
            return;
        }
        let mut physical = key.physical(interrupt && key.remaps_interrupt());
        if let Some(held) = self.keys.held(key) {
            held.retarget(&mut physical);
        }
        self.keys.suppress_character(key);
        let (legacy, mods) = if interrupt {
            self.keys.remember_interrupt(key, pane, physical);
            (Some(INTERRUPT), INTERRUPT_MODIFIERS)
        } else {
            self.keys.remember(key, pane, physical, true);
            (key.legacy_key(self.keys.composing), key.mods)
        };
        let follow_selection = !key.repeat() && self.client.selection_pending();
        for _ in 0..key.repeats {
            self.input_to(
                pane,
                follow_selection && physical.action == KeyAction::Press,
                Input::Physical {
                    event: Physical {
                        legacy_interrupt: interrupt,
                        ..physical.into()
                    },
                    legacy,
                    mods,
                },
            );
            physical.action = KeyAction::Repeat;
        }
        if !key.repeat() {
            self.note_key_input();
        }
    }

    fn key_callback(&mut self, index: usize) -> Result<KeyResult> {
        let Some((pane, vars)) = self.scene.as_ref().map(|scene| {
            let empty = Default::default();
            let vars = scene
                .active_frame()
                .map_or(empty, |frame| frame.user_vars.clone());
            (scene.active, vars)
        }) else {
            return Ok(KeyResult::Pass);
        };
        let result = self.options.shell_handlers.key(index, pane, &vars);
        self.run_script_pending(Some(pane));
        result
    }

    fn resolve_shortcut(&mut self, key: &KeyPress) -> Result<KeyRoute> {
        let resolved = self.shortcut.borrow_mut().resolve_step(
            key.vk,
            key.shortcut_modifiers(),
            key.repeat(),
            self.webview_focused(),
            Instant::now(),
            self.active_pane().map(|pane| (pane, key)),
        );
        self.run_deferred_keys();
        let mut callback_error = None;
        let step = finish_shortcut_step(resolved, |index| match self.key_callback(index) {
            Ok(KeyResult::Action(action)) => Shortcut::Action(action),
            Ok(KeyResult::Pass) => Shortcut::Pass,
            Ok(KeyResult::Consumed) => Shortcut::Consumed,
            Err(error) => {
                callback_error = Some(error);
                Shortcut::Pass
            }
        });
        if let Some(error) = callback_error {
            self.show_notice(format!("{error:#}"));
        }
        if step.leader_changed {
            if step.cancel_composition
                && let Ok(handle) = hwnd(&self.window)
            {
                self.keys.cancel_composition(handle);
            }
            self.window.request_redraw();
        }
        match step.decision {
            // The server checks this view's selection before delivering the interrupt.
            ShortcutDecision::CopyOrInterrupt => return Ok(KeyRoute::Interrupt),
            ShortcutDecision::Action {
                action,
                from_handler,
            } => match self.perform(action, None) {
                Err(error) if from_handler => {
                    self.show_notice(format!("TypeScript key function: {error:#}"))
                }
                result => result?,
            },
            ShortcutDecision::Route(route) => return Ok(route),
        }
        Ok(KeyRoute::Consumed)
    }

    pub(super) fn run_deferred_keys(&mut self) {
        let sequences = std::mem::take(&mut self.shortcut.borrow_mut().deferred);
        for sequence in sequences {
            self.finish_sequence(sequence);
        }
    }

    fn finish_sequence(&mut self, mut sequence: DeferredKeys) {
        // A page never queues native key events. A focus change must not
        // turn an old terminal callback into input for the new focus owner.
        let Some(&SavedEvent::Press(origin, _)) = sequence.first_event() else {
            return;
        };
        if self.webview_focused() || self.active_pane() != Some(origin) {
            return;
        }
        let consumed = sequence.consume_exact(|action| {
            let result = match action {
                Action::KeyCallback(n) => self.key_callback(n),
                action => Ok(KeyResult::Action(action)),
            };
            match result {
                Ok(KeyResult::Action(action)) => {
                    if let Err(error) = self.perform(action, Some(origin)) {
                        self.show_notice(format!("{error:#}"));
                    }
                    true
                }
                Ok(KeyResult::Consumed) => true,
                Ok(KeyResult::Pass) => false,
                Err(error) => {
                    self.show_notice(format!("{error:#}"));
                    false
                }
            }
        });
        for event in sequence.remaining(consumed) {
            match event {
                SavedEvent::Press(pane, key) => self.send_key(&key, pane, false),
                SavedEvent::Release(id, mods) => self.release_physical(id, mods),
            }
        }
    }

    fn key_released(&mut self, id: winit::keyboard::PhysicalKey, mods: KeyModifiers) {
        if !self.shortcut.borrow_mut().record_release(id, mods) {
            self.release_physical(id, mods);
        }
    }

    fn release_physical(&mut self, id: winit::keyboard::PhysicalKey, mods: KeyModifiers) {
        if let Some(held) = self.keys.take_release(id) {
            self.release_key(&held, mods);
        }
    }

    fn note_key_input(&mut self) {
        if self.blink.on_input(Instant::now()) {
            self.window.request_redraw();
        }
    }

    pub(super) fn release_keys(&mut self) {
        self.release_page_keys();
        for held in self.keys.release_all() {
            self.release_key(&held, KeyModifiers::default());
        }
        self.keys.reset_focus();
    }

    fn release_key(&mut self, held: &HeldKey, modifiers: KeyModifiers) {
        self.input_at(
            held.pane,
            Input::Physical {
                event: Physical::from(held.release(modifiers)),
                legacy: None,
                mods: self.keys.mods,
            },
        );
    }

    pub(super) fn ime(&mut self, event: Ime) -> Result<()> {
        if self.webview_focused() {
            return Ok(());
        }
        let pane = self.active_terminal();
        let handle = hwnd(&self.window)?;
        if self.shortcut.borrow().leader_is_active(Instant::now()) {
            if !matches!(event, Ime::Disabled) {
                self.keys.cancel_composition(handle);
            }
            return Ok(());
        }
        self.keys.push_ime(event, handle, pane);
        self.flush_keyboard(false)?;
        self.window.request_redraw();
        Ok(())
    }

    pub(super) fn perform(&mut self, action: Action, source_pane: Option<u64>) -> Result<()> {
        let command = match action {
            Action::SetCursorColor { color } => {
                self.cursor_color = color.as_deref().map(crate::config::parse_rgb).transpose()?;
                self.window.request_redraw();
                return Ok(());
            }
            Action::SpawnTab => Command::NewTab,
            Action::SpawnSshInNewTab(entry) => Command::OpenSsh(entry.host),
            Action::SpawnCommandInNewTab(entry) => {
                let Ok(command) = tab_command(entry) else {
                    self.show_notice("The launch directory cannot be sent to the session server");
                    return Ok(());
                };
                command
            }
            Action::SplitPane(direction) => Command::Split(direction),
            Action::ActivatePaneDirection(direction) => Command::FocusDirection(direction),
            Action::AdjustPaneSize(direction, cells) => Command::Adjust {
                direction,
                cells: i32::from(cells),
            },
            Action::SetSidebarOpen(_) | Action::AdjustSidebarWidth(_) => {
                if update_sidebar(&mut self.visual.renderer, action, self.size.0) {
                    self.resize()?;
                }
                return Ok(());
            }
            Action::ActivateTabRelative(delta) => Command::RelativeTab(delta),
            Action::ActivateTab(index) => {
                let tabs = self.scene.as_ref().map_or(0, |scene| scene.tabs);
                let Some(index) = laztty_session::resolve_tab_index(index, tabs) else {
                    return Ok(());
                };
                Command::FocusTab(index)
            }
            Action::ActivateTabById(id) => Command::FocusTabById(id),
            Action::CloseCurrentPane(confirm) | Action::CloseCurrentTab(confirm) => {
                let tab = matches!(action, Action::CloseCurrentTab(_));
                let Some(command) = close_command(self.active_pane(), tab, confirm, |label| {
                    self.confirm_dialog(label)
                })?
                else {
                    return Ok(());
                };
                command
            }
            Action::CloseTabById { id, confirm } => {
                let exists = self
                    .scene
                    .as_ref()
                    .is_some_and(|scene| scene.labels().iter().any(|label| label.id == Some(id)));
                if exists
                    && (!confirm || self.confirm_dialog("Close this tab and end its programs?")?)
                {
                    Command::CloseTabById(id)
                } else {
                    return Ok(());
                }
            }
            Action::ScrollByLine(lines) => {
                self.action_input(source_pane, Input::Scroll(-i32::from(lines)));
                return Ok(());
            }
            Action::ScrollByPrompt(prompts) => {
                self.action_input(source_pane, Input::ScrollByPrompt(prompts));
                return Ok(());
            }
            Action::ScrollByPage(pages) => {
                let rows = self
                    .scene
                    .as_ref()
                    .and_then(|scene| scene.active_frame())
                    .map_or(1, |frame| frame.rows);
                self.action_input(
                    source_pane,
                    Input::Scroll(-i32::from(pages) * i32::from(rows)),
                );
                return Ok(());
            }
            Action::PasteFrom if self.client.local_paste => {
                self.cancel_wheel();
                Command::PasteClipboard
            }
            Action::PasteFrom => {
                if let Some(text) = get_clipboard(hwnd(&self.window)?) {
                    self.action_input(source_pane, Input::Paste(text));
                }
                return Ok(());
            }
            Action::SendString(text) => {
                self.action_input(source_pane, Input::Text(text));
                return Ok(());
            }
            Action::ActivateKeyTable(table) => {
                self.shortcut.borrow_mut().key_tables.push(table);
                return Ok(());
            }
            Action::PopKeyTable => {
                self.shortcut.borrow_mut().key_tables.pop();
                return Ok(());
            }
            Action::MinimizeWindow => {
                self.window.set_minimized(true);
                return Ok(());
            }
            Action::ToggleMaximizeWindow => {
                self.window.set_maximized(!self.window.is_maximized());
                return Ok(());
            }
            Action::ToggleFullScreen => {
                let full = self
                    .window
                    .fullscreen()
                    .is_none()
                    .then_some(Fullscreen::Borderless(None));
                self.set_fullscreen(full)?;
                return self.resize();
            }
            Action::IncreaseFontSize => return self.zoom_by(Some(1)),
            Action::DecreaseFontSize => return self.zoom_by(Some(-1)),
            Action::ResetFontSize => return self.zoom_by(None),
            Action::ToggleBackdrop => return self.toggle_backdrop(),
            Action::Search
            | Action::ActivateCopyMode
            | Action::CopyTo
            | Action::CopyOrInterrupt
            | Action::ClearScrollback => {
                self.history_action(action, source_pane);
                return Ok(());
            }
            Action::ActivateCommandPalette | Action::ShowLauncher => {
                self.open_palette(matches!(action, Action::ShowLauncher));
                return Ok(());
            }
            Action::SpawnWindow
            | Action::SpawnCommandInNewWindow(_)
            | Action::SpawnSshInNewWindow(_) => {
                self.spawn_window(&action, source_pane);
                return Ok(());
            }
            Action::ReloadConfiguration => {
                self.reload(true);
                return Ok(());
            }
            Action::ReleaseWebViewFocus => {
                self.blur_surface();
                return Ok(());
            }
            Action::KeyCallback(index) => {
                if !self.webview_focused()
                    && let KeyResult::Action(action) = self.key_callback(index)?
                {
                    self.perform(action, source_pane)?;
                }
                return Ok(());
            }
        };
        if let Some(pane) = source_pane {
            self.client.send_from_pane(pane, command)?;
        } else {
            self.send(command);
        }
        Ok(())
    }
}

fn close_command(
    pane: Option<u64>,
    tab: bool,
    confirm: bool,
    ask: impl FnOnce(&str) -> Result<bool>,
) -> Result<Option<Command>> {
    let Some(pane) = pane else {
        return Ok(None);
    };
    let (command, label) = if tab {
        (
            Command::CloseTab { pane },
            "Close this tab and end its programs?",
        )
    } else {
        (
            Command::ClosePane(pane),
            "Close this pane and end its program?",
        )
    };
    Ok((!confirm || ask(label)?).then_some(command))
}

fn tab_command(entry: crate::config::LaunchCommand) -> Result<Command, std::ffi::OsString> {
    let cwd = entry
        .cwd
        .map(|path| path.into_os_string().into_string())
        .transpose()?;
    Ok(Command::Open {
        split: None,
        argv: entry.args,
        cwd,
    })
}

impl AttachedWindow {
    fn spawn_window(&mut self, action: &Action, source_pane: Option<u64>) {
        let base = match (
            &self.client.local,
            source_pane.or_else(|| self.active_pane()),
        ) {
            (Some(session), Some(pane)) => session.directory(pane),
            _ => Ok(self.options.cwd.clone()),
        };
        if let Err(error) =
            base.and_then(|cwd| crate::host::spawn_window(&self.options, cwd, action))
        {
            self.show_notice(format!("{error:#}"));
        }
    }

    pub(super) fn confirm_dialog(&self, label: &str) -> Result<bool> {
        let label: Vec<_> = label.encode_utf16().chain(Some(0)).collect();
        let hwnd = hwnd(&self.window)?;
        // SAFETY: `hwnd` is live and all UTF-16 string pointers live through `MessageBoxW`.
        Ok(unsafe {
            MessageBoxW(
                hwnd,
                label.as_ptr(),
                windows_sys::w!("laztty"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            )
        } == IDYES)
    }

    fn action_input(&mut self, source_pane: Option<u64>, input: Input) {
        if let Some(pane) = source_pane {
            self.input_at(pane, input);
        } else {
            self.input(input);
        }
    }

    pub(super) fn zoom_by(&mut self, delta: Option<i32>) -> Result<()> {
        if crate::gui::zoom_font(
            &mut self.visual.renderer,
            &self.options,
            &mut self.zoom,
            delta,
            dpi(&self.window),
            self.options.opacity,
        )? {
            self.displayed_layout = None;
            self.resize()?;
        }
        Ok(())
    }

    fn toggle_backdrop(&mut self) -> Result<()> {
        match crate::gui::toggle_backdrop(
            &mut self.visual.renderer,
            &self.options,
            hwnd(&self.window)?,
            self.options.background,
        ) {
            Ok((background, opacity)) => {
                self.options.background = background;
                self.options.opacity = opacity;
                self.window.request_redraw();
            }
            Err(error) => self.show_notice(error.to_string()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
