use super::{
    Host, inherited_named_pane_env,
    win32::{CONFIRM_CLOSE, show_error},
};
use crate::{
    clipboard::{get as get_clipboard, set as set_clipboard},
    config::{Action, LaunchTarget},
    palette::CommandPalette,
};
use anyhow::{Context, Result, ensure};
use laztty_core::Modifiers;
use laztty_surface::PANE_IPC_ENV;
use std::time::Instant;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use winit::window::Fullscreen;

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

    pub(super) fn perform(&mut self, action: Action) -> Result<()> {
        if !matches!(action, Action::SetCursorColor { .. }) {
            self.cancel_wheel_animation();
        }
        match action {
            Action::SetCursorColor { color } => {
                self.cursor_color = color.as_deref().map(crate::config::parse_rgb).transpose()?;
                self.invalidate();
            }
            Action::SpawnTab | Action::SpawnCommandInNewTab(_) | Action::SpawnSshInNewTab(_) => {
                let entry = match &action {
                    Action::SpawnCommandInNewTab(entry) => Some(LaunchTarget::Command(entry)),
                    Action::SpawnSshInNewTab(entry) => Some(LaunchTarget::Ssh(&entry.host)),
                    _ => None,
                };
                if let Err(error) = self.open_session(entry, None) {
                    self.config_error = Some(format!("New tab: {error:#}"));
                    self.invalidate();
                }
            }
            Action::SplitPane(direction) => {
                if let Err(error) = self.open_session(None, Some(direction)) {
                    self.config_error = Some(format!("Split pane: {error:#}"));
                    self.invalidate();
                }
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
            Action::CloseCurrentTab(confirm) => {
                if confirm {
                    // SAFETY: `self.hwnd` is live and `CONFIRM_CLOSE` carries only integer parameters.
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 1, 0);
                    }
                } else {
                    self.close_active_tab()?;
                }
            }
            Action::ActivateCopyMode => {
                if !self.pointer.has_terminal_gesture() {
                    self.renderer.reset_cursor_animation();
                    let displaced = self.overlay.enter_copy_mode();
                    self.cleanup_displaced_modal(displaced);
                    self.wheel.reset_remainder();
                    self.session.copy_command(laztty_core::CopyCommand::Start);
                }
            }
            Action::ClearScrollback => {
                self.session.clear_scrollback();
                self.pointer.clear_pressed_link();
                self.refresh_hover_position();
            }
            Action::Search => {
                if !self.pointer.has_terminal_gesture() {
                    // Tear down any active pane modal before starting a new session search so
                    // `end_search` on a prior search cannot overwrite the new search state.
                    let displaced = self.overlay.dismiss_pane_modal();
                    self.cleanup_displaced_modal(displaced);
                    let displaced = self.overlay.open_search(self.session.begin_search());
                    self.cleanup_displaced_modal(displaced);
                    self.wheel.reset_remainder();
                    self.invalidate();
                }
            }
            Action::SpawnWindow
            | Action::SpawnCommandInNewWindow(_)
            | Action::SpawnSshInNewWindow(_) => {
                let command = match &action {
                    Action::SpawnCommandInNewWindow(command) => {
                        Some(LaunchTarget::Command(command))
                    }
                    Action::SpawnSshInNewWindow(entry) => Some(LaunchTarget::Ssh(&entry.host)),
                    _ => None,
                };
                if let Err(error) = self.spawn_window(command) {
                    show_error(&format!("{error:#}"));
                }
                self.invalidate();
            }
            Action::ActivateCommandPalette | Action::ShowLauncher => {
                if !self.pointer.has_terminal_gesture() {
                    let displaced =
                        self.overlay
                            .open_palette(if matches!(action, Action::ShowLauncher) {
                                CommandPalette::launcher(
                                    &self.options.keys,
                                    &self.options.launch_menu,
                                )
                            } else {
                                CommandPalette::new(&self.options.keys)
                            });
                    self.cleanup_displaced_modal(displaced);
                    self.wheel.reset_remainder();
                    self.invalidate();
                }
            }
            Action::CopyTo => {
                self.copy();
            }
            Action::CopyOrInterrupt => {
                if !self.copy() {
                    self.interrupt()?;
                }
            }
            Action::PasteFrom => {
                if self.session.clipboard_paste_events()
                    && let Some(clipboard) = &self.notifications.clipboard_owner
                {
                    let contents = clipboard.snapshot();
                    if !contents.is_empty() {
                        self.clear_selection();
                        self.session.paste_clipboard(contents)?;
                    }
                } else if let Some(s) = get_clipboard(self.hwnd) {
                    self.clear_selection();
                    self.session.paste(&s)?;
                }
            }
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
            Action::CloseCurrentPane(confirm) => {
                if confirm {
                    // SAFETY: `self.hwnd` is live and `CONFIRM_CLOSE` carries only integer parameters.
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 0, 0);
                    }
                } else {
                    self.close_active_pane()?;
                }
            }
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
                if let Err(error) = self.toggle_backdrop() {
                    self.config_error = Some(format!("Backdrop: {error:#}"));
                    self.invalidate();
                }
            }
            Action::DisableDefaultAssignment | Action::KeyCallback(_) => (),
        }
        Ok(())
    }
}

pub(super) fn is_window_drag_chord(mods: Modifiers, win: bool) -> bool {
    !mods.alt && ((mods.ctrl && mods.shift && !win) || (!mods.ctrl && !mods.shift && win))
}
