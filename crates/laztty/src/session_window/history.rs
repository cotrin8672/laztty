use super::{AttachedWindow, hwnd};
use crate::{
    config::{Action, KeyMap, Palette},
    host::copy_mode,
    keyboard::KeyPress,
    session_wire::{Command, HistoryAction},
};
use laztty_terminal_api::{CopyCommand, KeyModifiers, Modifiers};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Search,
    Copy { jump: bool },
}

#[derive(Default)]
pub(super) struct ExitKey(Option<u16>);

impl ExitKey {
    pub(super) fn consumes(&mut self, vk: u16, repeated: bool) -> bool {
        if !repeated {
            self.0 = None;
        }
        self.0 == Some(vk)
    }

    pub(super) fn sticky(vk: u16) -> Self {
        Self(Some(vk))
    }
}

pub(super) enum Transition {
    PaneSwitch,
    OpenOverlay,
}

impl AttachedWindow {
    pub(super) fn history_active(&self) -> bool {
        self.modal.history_active()
    }

    pub(super) fn copying(&self) -> bool {
        self.modal.copying()
    }

    pub(super) fn close_history(&mut self, transition: Transition) {
        if let Some(command) = self.modal.displace(transition) {
            self.send(command);
        }
    }

    pub(super) fn history_action(&mut self, action: Action, source: Option<u64>) {
        let Some(pane) = source.or_else(|| self.active_terminal()) else {
            return;
        };
        if !self.client.history {
            self.show_notice("This session server does not support history actions");
            return;
        }
        let (mode, action) = history_binding(action, &self.options.palette);
        let Some(mode) = mode else {
            if self.send(Command::History { pane, action }) {
                self.pointer.stop_selection(pane);
            }
            return;
        };
        if self.pointer.terminal_gesture() {
            return;
        }
        self.release_pointer();
        self.restore_terminal_focus();
        self.visual.renderer.reset_cursor_animation();
        self.close_history(Transition::OpenOverlay);
        if self.send(Command::History { pane, action }) {
            self.modal.set_history(pane, Some(mode));
        }
    }

    pub(super) fn history_key(&mut self, key: &KeyPress) -> bool {
        if self.modal.consume_exit(key.vk, key.repeat()) {
            self.keys.suppress_character(key);
            return true;
        }
        let Some((pane, mode)) = self.modal.history() else {
            return false;
        };
        self.keys.suppress_character(key);
        if self.keys.composing {
            return true;
        }
        let action = match mode {
            Mode::Search => search_key(
                &self.options.keys,
                key.vk,
                key.shortcut_modifiers(),
                key.repeats,
                || hwnd(&self.window).ok().and_then(crate::clipboard::get),
            ),
            Mode::Copy { jump } => copy_key(key.vk, key.mods, key.repeats, jump),
        };
        if let Some(action) = action {
            let next = mode.send(action, |action| {
                self.send(Command::History { pane, action })
            });
            self.modal.set_history(pane, next);
            if next.is_none() {
                // A held exit key must not fire a shortcut after leaving the overlay.
                self.modal.hold_exit(key.vk);
            }
        } else if let Some(text) = key.text() {
            self.history_text(text, key.repeats);
        }
        true
    }

    pub(super) fn history_text(&mut self, text: &str, repeats: usize) -> bool {
        let Some((pane, mode)) = self.modal.history() else {
            return false;
        };
        let next = mode.text(text, repeats, |action| {
            self.send(Command::History { pane, action })
        });
        self.modal.set_history(pane, next);
        true
    }
}

fn history_binding(action: Action, palette: &Palette) -> (Option<Mode>, HistoryAction) {
    match action {
        Action::Search => (
            Some(Mode::Search),
            HistoryAction::Search {
                foreground: palette.selection_fg,
                background: palette.selection_bg,
            },
        ),
        Action::ActivateCopyMode => (
            Some(Mode::Copy { jump: false }),
            HistoryAction::copy_mode(CopyCommand::Start, 1),
        ),
        Action::CopyTo => (None, HistoryAction::Copy),
        Action::CopyOrInterrupt => (None, HistoryAction::CopyOrInterrupt),
        Action::ClearScrollback => (None, HistoryAction::ClearScrollback),
        _ => unreachable!("only history actions"),
    }
}

impl Mode {
    fn send(self, action: HistoryAction, send: impl FnOnce(HistoryAction) -> bool) -> Option<Self> {
        let next = match action {
            HistoryAction::Close | HistoryAction::Yank => None,
            HistoryAction::CopyMode { command, .. } => Some(Mode::Copy {
                jump: matches!(command, CopyCommand::StartJump { .. }),
            }),
            _ => Some(self),
        };
        if send(action) { next } else { Some(self) }
    }

    fn text(
        mut self,
        text: &str,
        repeats: usize,
        mut send: impl FnMut(HistoryAction) -> bool,
    ) -> Option<Self> {
        let chars = text.chars().filter(|c| !c.is_control());
        match self {
            Mode::Search => {
                let text: String = chars
                    .flat_map(|c| std::iter::repeat_n(c, repeats))
                    .collect();
                if !text.is_empty() {
                    send(HistoryAction::Append(text));
                }
            }
            Mode::Copy { .. } => {
                for c in chars {
                    let action = if matches!(self, Mode::Copy { jump: true }) {
                        HistoryAction::jump_target(c)
                    } else if let Some(command) = copy_mode::character(c) {
                        HistoryAction::copy_mode(command, repeats)
                    } else {
                        continue;
                    };
                    self = self.send(action, &mut send)?;
                }
            }
        }
        Some(self)
    }
}

fn search_key(
    keys: &KeyMap,
    vk: u16,
    mods: KeyModifiers,
    repeats: usize,
    clipboard: impl FnOnce() -> Option<String>,
) -> Option<HistoryAction> {
    search_control(vk, mods, repeats).or_else(|| match keys.lookup(vk, mods) {
        Some(Action::CopyTo | Action::CopyOrInterrupt) => Some(HistoryAction::Copy),
        Some(Action::PasteFrom) => Some(HistoryAction::Append(clipboard().unwrap_or_default())),
        _ => None,
    })
}

fn search_control(vk: u16, mods: KeyModifiers, repeats: usize) -> Option<HistoryAction> {
    use HistoryAction::*;
    let ctrl = mods.ctrl && !mods.alt && !mods.super_key;
    Some(match vk {
        VK_ESCAPE => Close,
        VK_BACK => Backspace(repeats.try_into().unwrap_or(u16::MAX)),
        VK_UP | VK_RETURN | VK_DOWN => Step {
            newer: vk == VK_DOWN,
            page: false,
        },
        VK_PRIOR | VK_NEXT => Step {
            newer: vk == VK_NEXT,
            page: true,
        },
        0x4e | 0x50 if ctrl => Step {
            newer: vk == 0x4e,
            page: false,
        },
        0x52 if ctrl => Cycle,
        0x55 if ctrl => ClearQuery,
        _ => return None,
    })
}

fn copy_key(vk: u16, mods: Modifiers, repeats: usize, jump: bool) -> Option<HistoryAction> {
    if jump {
        return copy_mode::cancels_jump(vk, mods)
            .then(|| HistoryAction::copy_mode(CopyCommand::CancelJump, 1));
    }
    let plain = !mods.ctrl && !mods.alt && !mods.shift;
    let ctrl = mods.ctrl && !mods.alt && !mods.shift;
    if plain && vk == u16::from(b'Y') {
        return Some(HistoryAction::Yank);
    }
    if plain && matches!(vk, VK_ESCAPE | 0x51) || ctrl && matches!(vk, 0x43 | 0x47) {
        return Some(HistoryAction::Close);
    }
    copy_mode::navigation(vk, mods).map(|command| HistoryAction::copy_mode(command, repeats))
}
