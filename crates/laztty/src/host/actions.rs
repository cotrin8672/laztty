use super::{
    Host, inherited_named_pane_env,
    pointer_capture::PointerCapture,
    win32::{CONFIRM_CLOSE, show_error},
};
use crate::{
    clipboard::{get as get_clipboard, set as set_clipboard},
    config::{Action, LaunchTarget},
    palette::CommandPalette,
};
use anyhow::{Context, Result, ensure};
use laztty_core::{ClipboardData, Modifiers};
use laztty_surface::PANE_IPC_ENV;
use std::time::Instant;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use winit::window::Fullscreen;

#[cfg(test)]
mod tests;

fn accepts_action(pointer: &PointerCapture, action: &Action) -> bool {
    match action {
        Action::ActivateCopyMode
        | Action::Search
        | Action::ActivateCommandPalette
        | Action::ShowLauncher => !pointer.has_terminal_gesture(),
        _ => true,
    }
}

fn launch_target(action: &Action) -> Option<LaunchTarget<'_>> {
    match action {
        Action::SpawnCommandInNewTab(command) | Action::SpawnCommandInNewWindow(command) => {
            Some(LaunchTarget::Command(command))
        }
        Action::SpawnSshInNewTab(entry) | Action::SpawnSshInNewWindow(entry) => {
            Some(LaunchTarget::Ssh(&entry.host))
        }
        _ => None,
    }
}

enum Paste {
    Formats(Vec<ClipboardData>),
    Text(String),
}

fn read_paste(
    events: bool,
    snapshot: impl FnOnce() -> Option<Vec<ClipboardData>>,
    text: impl FnOnce() -> Option<String>,
) -> Option<Paste> {
    if events && let Some(contents) = snapshot() {
        // The owner already attempted a read, even if it returned no supported formats.
        return (!contents.is_empty()).then_some(Paste::Formats(contents));
    }
    text().map(Paste::Text)
}

impl Host {
    pub(super) fn cleanup_displaced_modal(
        &mut self,
        displaced: super::modal_overlay::DisplacedModal,
    ) {
        if let Some(search) = displaced.search {
            self.session.end_search(search);
        }
        if displaced.copy_mode {
            self.session.copy_command(laztty_core::CopyCommand::Close);
        }
    }

    pub(super) fn copy(&self) -> bool {
        let Some(text) = self.session.selection_text() else {
            return false;
        };
        set_clipboard(self.notifications.clipboard_hwnd(self.hwnd), &text);
        true
    }

    pub(super) fn clear_selection(&mut self) {
        self.session.clear_selection();
        if self.timers.blink.on_input(Instant::now()) {
            self.invalidate();
        }
    }

    fn spawn_window(&self, entry: Option<LaunchTarget<'_>>) -> Result<()> {
        let base = self.session.active_directory();
        let cwd = match entry {
            Some(LaunchTarget::Command(item)) => item
                .cwd
                .as_ref()
                .map_or_else(|| base.clone(), |path| base.join(path)),
            _ => base,
        };
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let mut child = std::process::Command::new(std::env::current_exe()?);
        child.args(&self.options.window_args).arg("--cwd").arg(cwd);
        for key in PANE_IPC_ENV
            .into_iter()
            .chain([laztty_core::RESUME_TOKEN_ENV])
            .chain(inherited_named_pane_env().iter().copied())
        {
            child.env_remove(key);
        }
        match entry {
            Some(LaunchTarget::Command(item)) => {
                child.arg("--").args(&item.args);
            }
            Some(LaunchTarget::Ssh(host)) => {
                child.arg("--ssh").arg(host.as_str());
            }
            None => {}
        }
        child.spawn().context("start new terminal window")?;
        Ok(())
    }

    fn paste_from_clipboard(&mut self) -> Result<()> {
        let Some(paste) = read_paste(
            self.session.clipboard_paste_events(),
            || {
                self.notifications
                    .clipboard_owner
                    .as_ref()
                    .map(|owner| owner.snapshot())
            },
            || get_clipboard(self.hwnd),
        ) else {
            return Ok(());
        };
        self.clear_selection();
        match paste {
            Paste::Formats(contents) => self.session.paste_clipboard(contents),
            Paste::Text(text) => self.session.paste(&text),
        }
    }

    fn report_action_error(&mut self, label: &str, result: Result<()>) {
        if let Err(error) = result {
            self.config_error = Some(format!("{label}: {error:#}"));
            self.invalidate();
        }
    }

    pub(super) fn perform(&mut self, action: Action) -> Result<()> {
        if !matches!(action, Action::SetCursorColor { .. }) {
            self.cancel_wheel_animation();
        }
        if !accepts_action(&self.pointer, &action) {
            return Ok(());
        }
        match action {
            Action::SetCursorColor { color } => {
                self.cursor_color = color.as_deref().map(crate::config::parse_rgb).transpose()?;
                self.invalidate();
            }
            Action::SpawnTab | Action::SpawnCommandInNewTab(_) | Action::SpawnSshInNewTab(_) => {
                let result = self.open_session(launch_target(&action), None);
                self.report_action_error("New tab", result);
            }
            Action::SplitPane(direction) => {
                let result = self.open_session(None, Some(direction));
                self.report_action_error("Split pane", result);
            }
            Action::ActivatePaneDirection(direction) => {
                if let Some(id) = self.session.neighbor(direction) {
                    self.activate_pane(id)?;
                }
            }
            Action::AdjustPaneSize(direction, amount) => {
                if self
                    .session
                    .adjust_active_split(direction, i32::from(amount))
                {
                    self.relayout_sessions()?;
                    self.invalidate();
                }
            }
            Action::AdjustSidebarWidth(columns) => {
                if self
                    .renderer
                    .adjust_sidebar(i32::from(columns), self.size.0)
                {
                    self.relayout_sessions()?;
                    self.invalidate();
                }
            }
            Action::ActivateTabRelative(delta) => {
                self.activate_tab(self.session.relative_tab(delta))?
            }
            Action::ActivateTab(index) => {
                if let Some(index) = self.session.tab_index(index) {
                    self.activate_tab(index)?;
                }
            }
            Action::ActivateKeyTable(activation) => {
                self.shortcuts.borrow_mut().key_tables.push(activation)
            }
            Action::PopKeyTable => {
                self.shortcuts.borrow_mut().key_tables.pop();
            }
            Action::ReleaseWebViewFocus => self.restore_terminal_focus(),
            Action::CloseCurrentTab(true) | Action::CloseCurrentPane(true) => {
                let tab = matches!(action, Action::CloseCurrentTab(_));
                // SAFETY: `self.hwnd` is live and `CONFIRM_CLOSE` carries only integer parameters.
                unsafe {
                    PostMessageW(self.hwnd, CONFIRM_CLOSE, usize::from(tab), 0);
                }
            }
            Action::CloseCurrentTab(false) => self.close_active_tab()?,
            Action::CloseCurrentPane(false) => self.close_active_pane()?,
            Action::ActivateCopyMode => {
                self.renderer.reset_cursor_animation();
                let displaced = self.overlay.enter_copy_mode();
                self.cleanup_displaced_modal(displaced);
                self.wheel.reset_remainder();
                self.session.copy_command(laztty_core::CopyCommand::Start);
            }
            Action::ClearScrollback => {
                self.session.clear_scrollback();
                self.pointer.clear_pressed_link();
                self.refresh_hover_position();
            }
            Action::Search => {
                // Tear down any active pane modal before starting a new session search so
                // `end_search` on a prior search cannot overwrite the new search state.
                let displaced = self.overlay.dismiss_pane_modal();
                self.cleanup_displaced_modal(displaced);
                let displaced = self.overlay.open_search(self.session.begin_search());
                self.cleanup_displaced_modal(displaced);
                self.wheel.reset_remainder();
                self.invalidate();
            }
            Action::SpawnWindow
            | Action::SpawnCommandInNewWindow(_)
            | Action::SpawnSshInNewWindow(_) => {
                if let Err(error) = self.spawn_window(launch_target(&action)) {
                    show_error(&format!("{error:#}"));
                }
                self.invalidate();
            }
            Action::ActivateCommandPalette | Action::ShowLauncher => {
                let palette = if matches!(action, Action::ShowLauncher) {
                    CommandPalette::launcher(&self.options.keys, &self.options.launch_menu)
                } else {
                    CommandPalette::new(&self.options.keys)
                };
                let displaced = self.overlay.open_palette(palette);
                self.cleanup_displaced_modal(displaced);
                self.wheel.reset_remainder();
                self.invalidate();
            }
            Action::CopyTo => {
                self.copy();
            }
            Action::CopyOrInterrupt => {
                if !self.copy() {
                    self.interrupt()?;
                }
            }
            Action::PasteFrom => self.paste_from_clipboard()?,
            Action::SendString(s) => {
                self.clear_selection();
                self.session.text(&s)?;
            }
            Action::ScrollByLine(lines) => {
                self.session.scroll(-i32::from(lines));
            }
            Action::ScrollByPrompt(prompts) => self.session.scroll_by_prompt(prompts),
            Action::ScrollByPage(pages) => {
                self.session
                    .scroll(-i32::from(pages) * i32::from(self.cells.1));
            }
            Action::ReloadConfiguration => self.reload(true),
            Action::MinimizeWindow => self.window.set_minimized(true),
            Action::ToggleMaximizeWindow => {
                if self.window.fullscreen().is_some() {
                    self.set_fullscreen(None)?;
                }
                self.window.set_maximized(!self.window.is_maximized());
                self.resize(true)?;
                self.taskbar_order_pending = true;
            }
            Action::ToggleFullScreen => {
                let fullscreen = self
                    .window
                    .fullscreen()
                    .is_none()
                    .then_some(Fullscreen::Borderless(None));
                self.set_fullscreen(fullscreen)?;
                self.resize(true)?;
                self.taskbar_order_pending = true;
            }
            Action::IncreaseFontSize => self.zoom_by(Some(1))?,
            Action::DecreaseFontSize => self.zoom_by(Some(-1))?,
            Action::ResetFontSize => self.zoom_by(None)?,
            Action::ToggleBackdrop => {
                let result = self.toggle_backdrop();
                self.report_action_error("Backdrop", result);
            }
            Action::DisableDefaultAssignment | Action::KeyCallback(_) => (),
        }
        Ok(())
    }
}

pub(super) fn is_window_drag_chord(mods: Modifiers, win: bool) -> bool {
    !mods.alt && ((mods.ctrl && mods.shift && !win) || (!mods.ctrl && !mods.shift && win))
}
