use super::{AttachedWindow, Id, Surfaces, Target, scale};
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
use laztty_core::{KeyModifiers, Modifiers, MouseButton};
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

impl Surfaces {
    fn target(
        &self,
        point: POINT,
        visible: bool,
        covered: impl FnOnce() -> bool,
    ) -> Option<(Target, POINT)> {
        let captured = self.buttons != 0;
        if !visible || (!captured && covered()) {
            return None;
        }
        self.targets
            .iter()
            .rev()
            .filter(|t| !captured || Some(t.id) == self.focused)
            .find_map(|&target| target.point(point, captured).map(|local| (target, local)))
    }

    fn leave(&mut self) -> Option<(Id, Input)> {
        Some((
            self.hover.take()?,
            Input::Mouse {
                kind: WM_MOUSELEAVE,
                keys: 0,
                data: 0,
                x: 0,
                y: 0,
            },
        ))
    }

    fn cancel_drag(&mut self) -> impl Iterator<Item = (Id, Input)> + use<> {
        let mut buttons = std::mem::take(&mut self.buttons);
        let focused = self.focused;
        let releases = [MouseButton::Left, MouseButton::Middle, MouseButton::Right]
            .into_iter()
            .filter_map(move |button| {
                let (mask, _, kind) = button_message(button);
                if buttons & mask == 0 {
                    return None;
                }
                buttons &= !mask;
                Some((
                    focused?,
                    Input::Mouse {
                        kind,
                        keys: buttons,
                        data: 0,
                        x: -1,
                        y: -1,
                    },
                ))
            });
        releases.chain(self.leave())
    }

    fn focus(&mut self, next: Option<Id>) -> impl Iterator<Item = (Id, Input)> + use<> {
        let mut events = [None, None, None];
        if self.focused != next {
            if let Some(old) = self.focused {
                if self.composing {
                    events[0] = Some((old, Input::Preedit(String::new())));
                    self.composing = false;
                }
                events[1] = Some((old, Input::Focus(false)));
            }
            events[2] = next.map(|id| (id, Input::Focus(true)));
            self.focused = next;
        }
        events.into_iter().flatten()
    }

    fn mouse(
        &mut self,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
        mods: Modifiers,
    ) -> Option<Input> {
        let kind = if let Some((state, button)) = button {
            let (mask, down, up) = button_message(button);
            if state == ElementState::Pressed {
                self.buttons |= mask;
                down
            } else {
                if self.buttons & mask == 0 {
                    return None;
                }
                self.buttons &= !mask;
                up
            }
        } else {
            WM_MOUSEMOVE
        };
        Some(Input::Mouse {
            kind,
            keys: mouse_keys(self.buttons, mods),
            data: 0,
            x: point.x,
            y: point.y,
        })
    }

    fn wheel(
        &self,
        delta: MouseScrollDelta,
        point: POINT,
        mods: Modifiers,
    ) -> impl Iterator<Item = Input> + use<> {
        let (x, y) = wheel_deltas(delta);
        let keys = mouse_keys(self.buttons, mods);
        [(WM_MOUSEHWHEEL, x), (WM_MOUSEWHEEL, y)]
            .into_iter()
            .filter(|&(_, amount)| amount != 0)
            .map(move |(kind, amount)| Input::Mouse {
                kind,
                keys,
                data: amount as u32,
                x: point.x,
                y: point.y,
            })
    }

    fn ime(&mut self, event: &Ime) -> Option<Input> {
        match event {
            Ime::Enabled => {
                self.composing = true;
                None
            }
            Ime::Disabled => {
                self.composing = false;
                Some(Input::Preedit(String::new()))
            }
            Ime::Preedit(text, _) => Some(Input::Preedit(text.clone())),
            Ime::Commit(text) => Some(Input::Commit(text.clone())),
        }
    }

    fn key<'a>(
        &mut self,
        id: Id,
        vk: u16,
        mods: KeyModifiers,
        text: Option<&'a str>,
        repeats: usize,
    ) -> impl Iterator<Item = Input> + use<'a> {
        let cancel =
            !self.composing && vk == 27 && self.targets.iter().any(|t| t.form && t.id == id);
        if cancel {
            self.focused = None;
        }
        let count = if self.composing || cancel { 0 } else { repeats };
        let modifiers = u8::from(mods.alt)
            | u8::from(mods.ctrl) << 1
            | u8::from(mods.super_key) << 2
            | u8::from(mods.shift) << 3;
        let text = text
            .filter(|s| s.chars().all(|c| !c.is_control() || c == '\r'))
            .unwrap_or_default();
        let keys = (0..count).flat_map(move |_| {
            [true, false].map(|down| Input::Key {
                down,
                vk: vk.into(),
                modifiers,
                text: text.to_owned(),
            })
        });
        cancel.then_some(Input::Cancel).into_iter().chain(keys)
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
        self.surfaces.target(point, self.show_surfaces(), || {
            self.chrome.covers(point) || self.configured_point(point).is_some()
        })
    }
    pub(in crate::session_window) fn surface_leave(&mut self) {
        if let Some((id, input)) = self.surfaces.leave() {
            self.surface_input(id, input);
        }
    }
    pub(in crate::session_window) fn surface_cancel_drag(&mut self) {
        for (id, input) in self.surfaces.cancel_drag() {
            self.surface_input(id, input);
        }
    }
    fn focus_surface(&mut self, next: Option<Id>) {
        for (id, input) in self.surfaces.focus(next) {
            if matches!(input, Input::Focus(true)) {
                self.release_keys();
                self.restore_terminal_focus();
                if self.active_pane() != Some(id.0) {
                    self.send(Command::FocusPane(id.0));
                }
            }
            self.surface_input(id, input);
        }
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
        if let Some(input) = self.surfaces.mouse(point, button, self.keys.mods) {
            self.window.set_cursor(CursorIcon::Default);
            self.surface_input(target.id, input);
        }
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
        for input in self.surfaces.wheel(delta, point, self.keys.mods) {
            self.surface_input(target.id, input);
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
        if let Some(input) = self.surfaces.ime(event) {
            self.surface_input(id, input);
        }
        true
    }
    pub(in crate::session_window) fn surface_key(&mut self, key: &KeyPress) -> bool {
        let Some(id) = self.surface_keyboard() else {
            return false;
        };
        for input in self.surfaces.key(
            id,
            key.vk,
            key.shortcut_modifiers(),
            key.text(),
            key.repeats,
        ) {
            self.surface_input(id, input);
        }
        true
    }
}
