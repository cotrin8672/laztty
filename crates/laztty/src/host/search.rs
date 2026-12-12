use super::Host;
use crate::{
    clipboard::{get as get_clipboard, set as set_clipboard},
    config::Action,
    keyboard::KeyRoute,
};
use laztty_core::{Frame, KeyModifiers};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};

impl Host {
    pub(super) fn search_text(&mut self, text: &str, repeats: usize) -> bool {
        let Some(search) = self.overlay.search_mut() else {
            return false;
        };
        let filtered: String = text
            .chars()
            .filter(|c| !c.is_control())
            .flat_map(|c| std::iter::repeat_n(c, repeats))
            .collect();
        crate::search::append(search, &filtered);
        self.invalidate();
        true
    }

    pub(super) fn search_key(&mut self, vk: u16, mods: KeyModifiers, repeats: usize) -> KeyRoute {
        if self.keyboard.composing {
            return KeyRoute::Forward;
        }
        let ctrl = mods.ctrl && !mods.alt && !mods.super_key;
        if vk == VK_ESCAPE {
            if let Some(search) = self.overlay.take_search() {
                self.session.end_search(search);
            }
            self.invalidate();
            return KeyRoute::Consumed;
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
                k if ctrl && k == u16::from(b'U') => search.set_query(String::new(), search.kind()),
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
                _ => return KeyRoute::Forward,
            }
        }
        self.invalidate();
        KeyRoute::Consumed
    }

    pub(super) fn draw_search_overlay(&self, frame: &mut Frame) {
        if let Some(search) = self.overlay.search() {
            let fg = self
                .options
                .palette
                .selection_fg
                .unwrap_or(frame.default_bg);
            let bg = self
                .options
                .palette
                .selection_bg
                .unwrap_or(frame.default_fg);
            crate::search::draw(search, frame, fg, bg);
        }
    }
}
