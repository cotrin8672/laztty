use super::{AttachedWindow, Id, Target, scale};
#[cfg(test)]
mod tests;
use crate::{
    host::webview::{
        input::{button_message, mouse_keys, wheel_deltas},
        placement::pointer_in_viewport,
    },
    keyboard::KeyPress,
    session_wire::Command,
    surface_host::Input,
};
use laztty_core::MouseButton;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL},
    },
};
use winit::{
    event::{ElementState, Ime, MouseScrollDelta},
    window::CursorIcon,
};

impl Target {
    fn point(self, point: POINT, captured: bool) -> Option<POINT> {
        let (local, inside) = pointer_in_viewport(self.placement, point);
        let rect = self.placement.bounds;
        (captured || inside).then(|| POINT {
            x: scale(local.x, self.size.0 as i32, rect.right - rect.left),
            y: scale(local.y, self.size.1 as i32, rect.bottom - rect.top),
        })
    }
}

impl AttachedWindow {
    fn surface_input(&mut self, (pane, id): Id, input: Input) {
        if self.layout_displayed() {
            self.send(Command::Surface { pane, id, input });
        }
    }
    pub(in crate::session_window) fn surface_target(
        &self,
        point: POINT,
    ) -> Option<(Target, POINT)> {
        if !self.show_surfaces() {
            return None;
        }
        let captured = self.surfaces.buttons != 0;
        if !captured && (self.chrome.covers(point) || self.configured_point(point).is_some()) {
            return None;
        }
        self.surfaces
            .targets
            .iter()
            .rev()
            .filter(|t| !captured || Some(t.id) == self.surfaces.focused)
            .find_map(|&target| target.point(point, captured).map(|local| (target, local)))
    }
    pub(in crate::session_window) fn surface_leave(&mut self) {
        if let Some(id) = self.surfaces.hover.take() {
            self.surface_input(
                id,
                Input::Mouse {
                    kind: WM_MOUSELEAVE,
                    keys: 0,
                    data: 0,
                    x: 0,
                    y: 0,
                },
            );
        }
    }
    pub(in crate::session_window) fn surface_cancel_drag(&mut self) {
        if let Some(id) = self.surfaces.focused {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, kind) = button_message(button);
                if self.surfaces.buttons & mask != 0 {
                    self.surfaces.buttons &= !mask;
                    self.surface_input(
                        id,
                        Input::Mouse {
                            kind,
                            keys: self.surfaces.buttons,
                            data: 0,
                            x: -1,
                            y: -1,
                        },
                    );
                }
            }
        }
        self.surfaces.buttons = 0;
        self.surface_leave();
    }
    fn focus_surface(&mut self, next: Option<Id>) {
        if self.surfaces.focused == next {
            return;
        }
        if let Some(old) = self.surfaces.focused.take() {
            if self.surfaces.composing {
                self.surface_input(old, Input::Preedit(String::new()));
                self.surfaces.composing = false;
            }
            self.surface_input(old, Input::Focus(false));
        }
        if let Some(id) = next {
            self.release_keys();
            self.restore_terminal_focus();
            if self.active_pane() != Some(id.0) {
                self.send(Command::FocusPane(id.0));
            }
            self.surface_input(id, Input::Focus(true));
        }
        self.surfaces.focused = next;
    }

    pub(in crate::session_window) fn surface_pointer(
        &mut self,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
    ) -> bool {
        let pressed = matches!(button, Some((ElementState::Pressed, _)));
        let hit = self.surface_target(point);
        if pressed {
            self.focus_surface(hit.map(|(target, _)| target.id));
        }
        let Some((target, point)) = hit else {
            self.surface_leave();
            return false;
        };
        if self.surfaces.hover != Some(target.id) {
            self.configured.leave();
            self.surface_leave();
            self.surfaces.hover = Some(target.id);
        }
        let kind = if let Some((_, button)) = button {
            let (mask, down, up) = button_message(button);
            if pressed {
                self.surfaces.buttons |= mask;
                down
            } else {
                if self.surfaces.buttons & mask == 0 {
                    return true;
                }
                self.surfaces.buttons &= !mask;
                up
            }
        } else {
            WM_MOUSEMOVE
        };
        self.window.set_cursor(CursorIcon::Default);
        let keys = mouse_keys(self.surfaces.buttons, self.keys.mods);
        self.surface_input(
            target.id,
            Input::Mouse {
                kind,
                keys,
                data: 0,
                x: point.x,
                y: point.y,
            },
        );
        true
    }
    pub(in crate::session_window) fn surface_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
    ) -> bool {
        let Some((target, point)) = self.surface_target(point) else {
            return false;
        };
        let (x, y) = wheel_deltas(delta);
        let keys = mouse_keys(self.surfaces.buttons, self.keys.mods);
        for (kind, amount) in [(WM_MOUSEHWHEEL, x), (WM_MOUSEWHEEL, y)] {
            if amount != 0 {
                self.surface_input(
                    target.id,
                    Input::Mouse {
                        kind,
                        keys,
                        data: amount as u32,
                        x: point.x,
                        y: point.y,
                    },
                );
            }
        }
        true
    }

    fn surface_keyboard(&self) -> Option<Id> {
        self.surfaces
            .focused
            .filter(|_| self.show_surfaces() && !self.configured.focused())
    }
    pub(in crate::session_window) fn surface_text(&mut self, text: &str) -> bool {
        let Some(id) = self.surface_keyboard() else {
            return false;
        };
        self.surface_input(id, Input::Commit(text.to_owned()));
        true
    }
    pub(in crate::session_window) fn surface_ime(&mut self, event: &Ime) -> bool {
        let Some(id) = self.surface_keyboard() else {
            return false;
        };
        match event {
            Ime::Enabled => self.surfaces.composing = true,
            Ime::Disabled => {
                self.surfaces.composing = false;
                self.surface_input(id, Input::Preedit(String::new()));
            }
            Ime::Preedit(text, _) => self.surface_input(id, Input::Preedit(text.clone())),
            Ime::Commit(text) => self.surface_input(id, Input::Commit(text.clone())),
        }
        true
    }
    pub(in crate::session_window) fn surface_key(&mut self, key: &KeyPress) -> bool {
        let Some(id) = self.surface_keyboard() else {
            return false;
        };
        if self.surfaces.composing {
            return true;
        }
        if key.vk == 27
            && self
                .surfaces
                .targets
                .iter()
                .any(|target| target.form && target.id == id)
        {
            self.surface_input(id, Input::Cancel);
            self.surfaces.focused = None;
            return true;
        }
        let modifiers = u8::from(key.mods.alt)
            | u8::from(key.mods.ctrl) << 1
            | u8::from(key.shortcut_modifiers().super_key) << 2
            | u8::from(key.mods.shift) << 3;
        let text = key
            .text()
            .filter(|s| s.chars().all(|c| !c.is_control() || c == '\r'))
            .unwrap_or_default();
        for _ in 0..key.repeats {
            for down in [true, false] {
                self.surface_input(
                    id,
                    Input::Key {
                        down,
                        vk: key.vk.into(),
                        modifiers,
                        text: text.to_owned(),
                    },
                );
            }
        }
        true
    }
}
