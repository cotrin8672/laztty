//! Route already paired native/winit keys. A page has logical focus only,
//! so the terminal's regular shortcut resolver sees each press first.
use super::AttachedWindow;
use crate::{
    config::Shortcut,
    keyboard::{KeyboardEvent, key_modifiers},
    session_window::keyboard::PageKeys,
    webview::WebView,
};
use anyhow::Result;
use laztty_terminal_api::KeyModifiers;
use laztty_webview_protocol::{
    Input,
    input::{Key, Modifiers},
};
use winit::platform::scancode::PhysicalKeyExtScancode;

impl AttachedWindow {
    pub(in crate::session_window) fn release_page_keys(&mut self) {
        let surfaces = &mut self.visual.surfaces;
        let page = surfaces.focused.and_then(|id| surfaces.pages.get(&id));
        for release in key_releases(&mut surfaces.pressed) {
            if let Some(page) = page
                && let Err(error) = page.view.input(release)
            {
                tracing::warn!("release Orzma key: {error:#}");
            }
        }
    }

    pub(in crate::session_window) fn page_keyboard(&mut self, input: KeyboardEvent) -> Result<()> {
        let Some(id) = self.visual.surfaces.focused else {
            return Ok(());
        };
        if let KeyboardEvent::Key(key) = &input {
            self.keys.suppress_character(key);
            let (shortcut, _) = self.shortcut.borrow_mut().resolve_webview(
                key.vk,
                key.shortcut_modifiers(),
                key.repeat(),
            );
            self.run_deferred_keys();
            if !matches!(shortcut, Shortcut::Pass) {
                if let Shortcut::Action(action) = shortcut {
                    self.perform(action, None)?;
                }
                self.window.request_redraw();
                return Ok(());
            }
        }
        let surfaces = &mut self.visual.surfaces;
        let Some(page) = surfaces.pages.get(&id) else {
            return Ok(());
        };
        if let Err(error) = forward(&page.view, &mut surfaces.pressed, input) {
            self.surface_failed(id, error);
        }
        Ok(())
    }
}

fn key_releases(pressed: &mut PageKeys) -> impl Iterator<Item = Input> {
    pressed.drain().map(|(id, code)| Input::Key {
        event: Key::Up,
        code,
        scan: id.to_scancode().unwrap_or_default(),
        modifiers: Modifiers::default(),
    })
}

fn forward(page: &WebView, pressed: &mut PageKeys, input: KeyboardEvent) -> Result<()> {
    let send = |event, code, scan, mods: KeyModifiers| {
        page.input(Input::Key {
            event,
            code,
            scan,
            modifiers: Modifiers {
                shift: mods.shift,
                control: mods.ctrl,
                alt: mods.alt,
                meta: mods.super_key,
            },
        })
    };
    match input {
        KeyboardEvent::Key(key) => {
            let id = key.identity();
            if key.repeat() && !pressed.contains_key(&id) {
                // A one-shot shortcut may have expired since its captured down.
                return Ok(());
            }
            let scan = id.to_scancode().unwrap_or_default();
            let mods = key.shortcut_modifiers();
            for i in 0..key.repeats {
                let repeat = key.repeat() || i != 0;
                send(Key::Down { repeat }, key.vk, scan, mods)?;
                for unit in key.text().unwrap_or_default().encode_utf16() {
                    send(Key::Character, unit, scan, mods)?;
                }
            }
            pressed.insert(id, key.vk);
        }
        KeyboardEvent::Text(text, repeats, _) => {
            let mods = key_modifiers();
            for _ in 0..repeats {
                for unit in text.encode_utf16() {
                    send(Key::Character, unit, 0, mods)?;
                }
            }
        }
        KeyboardEvent::Release(id, mods) => {
            if let Some(code) = pressed.remove(&id) {
                send(Key::Up, code, id.to_scancode().unwrap_or_default(), mods)?;
            }
        }
        KeyboardEvent::ImeCommit(..) | KeyboardEvent::SystemF4(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{KeyCode, PhysicalKey};

    #[test]
    fn blur_releases_only_forwarded_keys_once_with_original_scan() {
        let id = PhysicalKey::Code(KeyCode::ArrowLeft);
        let mut pressed = PageKeys::from([(id, 0x25)]);
        assert_eq!(
            key_releases(&mut pressed).collect::<Vec<_>>(),
            [Input::Key {
                event: Key::Up,
                code: 0x25,
                scan: id.to_scancode().unwrap(),
                modifiers: Modifiers::default(),
            }]
        );
        assert_eq!(key_releases(&mut pressed).count(), 0);
    }
}
