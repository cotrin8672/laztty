use super::{AttachedWindow, hwnd};
use crate::{
    config::Action,
    host::copy_mode,
    keyboard::KeyPress,
    session_wire::{Command, HistoryAction},
};
use laztty_core::{CopyCommand, KeyModifiers, Modifiers};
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
    fn consumes(&mut self, vk: u16, repeated: bool) -> bool {
        if !repeated {
            self.0 = None;
        }
        self.0 == Some(vk)
    }
}

pub(super) enum Transition {
    PaneSwitch,
    OpenOverlay,
}

impl Transition {
    fn displace(
        self,
        history: &mut Option<(u64, Mode)>,
        palette: &mut Option<crate::palette::CommandPalette>,
    ) -> Option<Command> {
        if matches!(self, Self::OpenOverlay) {
            *palette = None;
        }
        let (pane, _) = history.take()?;
        Some(Command::History {
            pane,
            action: HistoryAction::Close,
        })
    }
}

impl AttachedWindow {
    pub(super) fn history_active(&self) -> bool {
        self.history.is_some()
    }

    pub(super) fn copying(&self) -> bool {
        matches!(self.history, Some((_, Mode::Copy { .. })))
    }

    pub(super) fn close_history(&mut self, transition: Transition) {
        if let Some(command) = transition.displace(&mut self.history, &mut self.palette) {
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
        let (mode, action) = match action {
            Action::Search => (
                Mode::Search,
                HistoryAction::Search {
                    foreground: self.options.palette.selection_fg,
                    background: self.options.palette.selection_bg,
                },
            ),
            Action::ActivateCopyMode => (Mode::Copy { jump: false }, copy(CopyCommand::Start, 1)),
            Action::CopyTo | Action::CopyOrInterrupt | Action::ClearScrollback => {
                let action = match action {
                    Action::CopyTo => HistoryAction::Copy,
                    Action::CopyOrInterrupt => HistoryAction::CopyOrInterrupt,
                    _ => HistoryAction::ClearScrollback,
                };
                if self.send(Command::History { pane, action }) {
                    self.pointer.stop_selection(pane);
                }
                return;
            }
            _ => unreachable!("only history actions"),
        };
        if self.pointer.terminal_gesture() {
            return;
        }
        self.release_pointer();
        self.restore_terminal_focus();
        self.renderer.reset_cursor_animation();
        self.close_history(Transition::OpenOverlay);
        if self.send(Command::History { pane, action }) {
            self.history = Some((pane, mode));
        }
    }

    pub(super) fn history_key(&mut self, key: &KeyPress) -> bool {
        if self.history_exit.consumes(key.vk, key.repeat()) {
            self.keys.suppress_character(key);
            return true;
        }
        let Some((pane, mode)) = self.history else {
            return false;
        };
        self.keys.suppress_character(key);
        if self.keys.composing {
            return true;
        }
        let action = match mode {
            Mode::Search => self.search_key(key),
            Mode::Copy { jump } => copy_key(key.vk, key.mods, key.repeats, jump),
        };
        if let Some(action) = action {
            self.history_send(pane, action);
            if self.history.is_none() {
                // A held exit key must not fire a shortcut after leaving the overlay.
                self.history_exit = ExitKey(Some(key.vk));
            }
        } else if let Some(text) = key.text() {
            self.history_text(text, key.repeats);
        }
        true
    }

    fn history_send(&mut self, pane: u64, action: HistoryAction) {
        let next = match action {
            HistoryAction::Close | HistoryAction::Yank => None,
            HistoryAction::CopyMode { command, .. } => Some((
                pane,
                Mode::Copy {
                    jump: matches!(command, CopyCommand::StartJump { .. }),
                },
            )),
            _ => self.history,
        };
        if self.send(Command::History { pane, action }) {
            self.history = next;
        }
    }

    pub(super) fn history_text(&mut self, text: &str, repeats: usize) -> bool {
        let Some((pane, mode)) = self.history else {
            return false;
        };
        let chars = text.chars().filter(|c| !c.is_control());
        match mode {
            Mode::Search => {
                let text: String = chars
                    .flat_map(|c| std::iter::repeat_n(c, repeats))
                    .collect();
                if !text.is_empty() {
                    self.history_send(pane, HistoryAction::Append(text));
                }
            }
            Mode::Copy { .. } => {
                for c in chars {
                    if matches!(self.history, Some((_, Mode::Copy { jump: true }))) {
                        self.history_send(
                            pane,
                            HistoryAction::CopyMode {
                                command: CopyCommand::CancelJump,
                                repeats: 1,
                                target: Some(c),
                            },
                        );
                    } else if let Some(command) = copy_mode::character(c) {
                        self.history_send(pane, copy(command, repeats));
                    }
                }
            }
        }
        true
    }

    fn search_key(&self, key: &KeyPress) -> Option<HistoryAction> {
        let mods = key.shortcut_modifiers();
        search_control(key.vk, mods, key.repeats).or_else(|| {
            match self.options.keys.lookup(key.vk, mods) {
                Some(Action::CopyTo | Action::CopyOrInterrupt) => Some(HistoryAction::Copy),
                Some(Action::PasteFrom) => Some(HistoryAction::Append(
                    hwnd(&self.window)
                        .ok()
                        .and_then(crate::clipboard::get)
                        .unwrap_or_default(),
                )),
                _ => None,
            }
        })
    }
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

fn copy(command: CopyCommand, repeats: usize) -> HistoryAction {
    HistoryAction::CopyMode {
        command,
        repeats: repeats.try_into().unwrap_or(u16::MAX),
        target: None,
    }
}

fn copy_key(vk: u16, mods: Modifiers, repeats: usize, jump: bool) -> Option<HistoryAction> {
    if jump {
        return copy_mode::cancels_jump(vk, mods).then(|| copy(CopyCommand::CancelJump, 1));
    }
    let plain = !mods.ctrl && !mods.alt && !mods.shift;
    let ctrl = mods.ctrl && !mods.alt && !mods.shift;
    if plain && vk == u16::from(b'Y') {
        return Some(HistoryAction::Yank);
    }
    if plain && matches!(vk, VK_ESCAPE | 0x51) || ctrl && matches!(vk, 0x43 | 0x47) {
        return Some(HistoryAction::Close);
    }
    copy_mode::navigation(vk, mods).map(|command| copy(command, repeats))
}
