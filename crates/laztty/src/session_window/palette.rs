use super::{AttachedWindow, hwnd};
use crate::{
    clipboard::get as get_clipboard, config::Action, keyboard::KeyPress, palette::CommandPalette,
};
use anyhow::Result;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};

fn input_keys(
    palette: &mut CommandPalette,
    text: &str,
    repeats: usize,
    grid: (u16, u16),
) -> Option<Action> {
    for c in text.chars().filter(|c| !c.is_control()) {
        for _ in 0..repeats {
            if let Some(action) = palette.input_char(c, grid) {
                return Some(action);
            }
        }
    }
    None
}

impl AttachedWindow {
    pub(super) fn draw_input_overlay(
        &self,
        active: u64,
        panes: &mut [(laztty_session::PanePlacement, laztty_terminal_api::Frame)],
    ) {
        let Some((_, frame)) = panes.iter_mut().find(|(p, _)| p.id == active) else {
            return;
        };
        if frame.rows == 0 || frame.cols == 0 {
            return;
        }
        if let Some(palette) = self.modal.palette() {
            palette.draw(frame);
        }
        if self.keys.composition_pane.is_none_or(|id| id == active)
            && let Some(preedit) = &self.keys.preedit
        {
            preedit.paint(frame, self.options.palette.compose_cursor);
        }
    }

    pub(super) fn open_palette(&mut self, launcher: bool) {
        if self.pointer.terminal_gesture() {
            return;
        }
        self.release_pointer();
        self.cancel_wheel();
        self.close_history(super::history::Transition::OpenOverlay);
        self.restore_terminal_focus();
        self.modal.open_palette(if launcher {
            CommandPalette::launcher(&self.options.keys, &self.options.launch_menu)
        } else {
            CommandPalette::new(&self.options.keys)
        });
        self.window.request_redraw();
    }

    pub(super) fn palette_text(&mut self, text: &str, repeats: usize) {
        let grid = self.palette_grid();
        let Some(palette) = self.modal.palette_mut() else {
            return;
        };
        if let Some(action) = input_keys(palette, text, repeats, grid) {
            self.palette_action(action);
            return;
        }
        self.window.request_redraw();
    }

    pub(super) fn palette_action(&mut self, action: Action) {
        self.modal.close_palette();
        self.window.request_redraw();
        if let Err(error) = self.perform(action, None) {
            self.show_notice(format!("{error:#}"));
        }
    }

    pub(super) fn palette_grid(&self) -> (u16, u16) {
        self.scene
            .as_ref()
            .and_then(|scene| {
                scene
                    .placements()
                    .find(|p| p.id == scene.active)
                    .map(|p| (p.rect.w, p.rect.h))
            })
            .unwrap_or_default()
    }

    pub(super) fn palette_key(&mut self, key: &KeyPress) -> Result<bool> {
        let grid = self.palette_grid();
        let Some(palette) = self.modal.palette_mut() else {
            return Ok(false);
        };
        self.keys.suppress_character(key);
        if self.keys.composing {
            return Ok(true);
        }
        let mods = key.shortcut_modifiers();
        let repeats = key.repeats;
        let binding = self.options.keys.lookup(key.vk, mods);
        let launcher_ctrl = palette.is_launcher() && mods.ctrl && !mods.alt && !mods.super_key;
        match key.vk {
            VK_ESCAPE => self.modal.close_palette(),
            VK_RETURN => {
                if let Some(action) = palette.action() {
                    self.palette_action(action);
                }
            }
            VK_BACK => {
                for _ in 0..repeats {
                    palette.backspace();
                }
            }
            VK_UP => palette.move_by(-(repeats as isize)),
            VK_DOWN => palette.move_by(repeats as isize),
            0x50 | 0x4b if launcher_ctrl => palette.move_by(-(repeats as isize)),
            0x4e | 0x4a if launcher_ctrl => palette.move_by(repeats as isize),
            VK_HOME => palette.move_by(isize::MIN),
            VK_END => palette.move_by(isize::MAX),
            VK_PRIOR => palette.move_by(-(grid.1 as isize)),
            VK_NEXT => palette.move_by(grid.1 as isize),
            _ if matches!(
                binding,
                Some(Action::ActivateCommandPalette | Action::ShowLauncher)
            ) =>
            {
                self.modal.close_palette();
            }
            _ if matches!(binding, Some(Action::PasteFrom)) => {
                if let Some(text) = get_clipboard(hwnd(&self.window)?) {
                    palette.type_text(&text);
                }
            }
            _ => {
                if let Some(text) = key.text() {
                    self.palette_text(text, repeats);
                }
            }
        }
        self.window.request_redraw();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_dispatches_only_visible_keys_and_filters_committed_text() {
        let mut palette = CommandPalette::launcher(&Default::default(), &[]);
        assert!(input_keys(&mut palette, "1", 1, (1, 1)).is_none());
        assert!(matches!(
            input_keys(&mut palette, "1", 2, (80, 10)),
            Some(Action::SpawnWindow)
        ));
        assert!(input_keys(&mut palette, "/new\n", 1, (80, 10)).is_none());
        palette.type_text(" tab");
        assert!(matches!(palette.action(), Some(Action::SpawnTab)));
        let mut palette = CommandPalette::launcher(&Default::default(), &[]);
        palette.type_text("1");
        assert!(palette.action().is_none());
    }
}
