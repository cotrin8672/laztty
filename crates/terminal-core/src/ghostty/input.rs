use super::{NativeEvent, Terminal};
use crate::{
    Key, KeyAction, Modifiers, MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent,
    input::{associated_text_bytes, modified_space, paste_bytes, text_bytes, win32_key},
};
use anyhow::Result;

impl Terminal {
    pub(crate) fn set_win32_input(&mut self, enabled: bool) {
        self.native.set_win32_input(enabled);
    }

    pub(crate) fn take_events(&mut self) -> Vec<NativeEvent> {
        let native = self.native.take_events();
        if self.apc_events.is_empty() {
            return native;
        }
        let mut events = std::mem::take(&mut self.apc_events);
        events.extend(native);
        events
    }

    pub(crate) fn mouse_bytes(
        &mut self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: Option<MousePixels>,
    ) -> Result<Vec<u8>> {
        self.native.mouse_bytes(event, col, row, mods, pixels)
    }

    pub(crate) fn set_cell_size(&mut self, width: u32, height: u32) {
        self.cell_size = (width.max(1), height.max(1));
        self.native.set_cell_size(width, height);
    }

    pub(crate) fn text_bytes(&self, text: &str) -> Vec<u8> {
        text_bytes(text, self.native.win32_input())
    }

    pub(crate) fn paste_bytes(&self, text: &str) -> Vec<u8> {
        paste_bytes(
            text,
            self.native.bracketed_paste(),
            self.native.win32_input(),
        )
    }

    pub(crate) fn key_bytes(&mut self, key: Key, mods: Modifiers) -> Result<Vec<u8>> {
        let win32 = self.native.win32_input();
        // ConPTY drops a Ctrl+Space NUL in VT input mode. Preserve the
        // disambiguated chord for full-screen apps and console input otherwise.
        if matches!(key, Key::Space)
            && mods.ctrl
            && (self.native.kitty_keyboard_flags().disambiguate()
                || (win32 && self.native.alternate()))
        {
            return Ok(modified_space(mods));
        }
        if win32 {
            return Ok(win32_key(key, mods));
        }
        let mut event = PhysicalKeyEvent {
            modifiers: mods.into(),
            ..Default::default()
        };
        event.key = match key {
            Key::Up => PhysicalKey::ARROW_UP,
            Key::Down => PhysicalKey::ARROW_DOWN,
            Key::Left => PhysicalKey::ARROW_LEFT,
            Key::Right => PhysicalKey::ARROW_RIGHT,
            Key::Home => PhysicalKey::HOME,
            Key::End => PhysicalKey::END,
            Key::Insert => PhysicalKey::INSERT,
            Key::Delete => PhysicalKey::DELETE,
            Key::PageUp => PhysicalKey::PAGE_UP,
            Key::PageDown => PhysicalKey::PAGE_DOWN,
            Key::Function(n @ 1..=12) => {
                PhysicalKey::from_code(PhysicalKey::F1.code() + u32::from(n - 1))
            }
            Key::Function(_) => return Ok(Vec::new()),
            Key::Enter => PhysicalKey::ENTER,
            Key::Tab => PhysicalKey::TAB,
            Key::Backspace => PhysicalKey::BACKSPACE,
            Key::Escape => PhysicalKey::ESCAPE,
            Key::Space => {
                event.unshifted = Some(' ');
                event.text = Some(" ");
                PhysicalKey::SPACE
            }
            Key::ControlLetter { letter, .. } if letter.is_ascii_uppercase() => {
                let index = usize::from(letter - b'A');
                let letters = if mods.shift {
                    "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
                } else {
                    "abcdefghijklmnopqrstuvwxyz"
                };
                event.modifiers.ctrl = true;
                event.unshifted = Some(char::from(letter.to_ascii_lowercase()));
                event.text = Some(&letters[index..=index]);
                PhysicalKey::from_code(PhysicalKey::A.code() + index as u32)
            }
            Key::ControlLetter { .. } => return Ok(Vec::new()),
        };
        self.native.encode_key(event)
    }

    /// Returns no encoded event while the terminal uses legacy input.
    pub(crate) fn physical_key_bytes(
        &mut self,
        event: PhysicalKeyEvent<'_>,
    ) -> Result<Option<(Vec<u8>, bool)>> {
        let flags = self.native.kitty_keyboard_flags();
        if flags.is_empty() {
            return Ok(None);
        }
        let bytes = self.native.encode_key(event)?;
        // Plain UTF-8 output has no paired release. Ghostty also reserves
        // these three release events for the report-all-keys mode.
        let escape = bytes.starts_with(b"\x1b[");
        let report_release = event.action == KeyAction::Press
            && flags.report_event_types()
            && escape
            && (flags.report_all_keys()
                || !matches!(
                    event.key,
                    PhysicalKey::ENTER | PhysicalKey::TAB | PhysicalKey::BACKSPACE
                ));
        if flags.report_all_keys() && flags.report_associated_text() && !escape && !bytes.is_empty()
        {
            // With no key identity Ghostty falls back to UTF-8 text. The
            // text-only form uses key zero when associated text is requested.
            return Ok(Some((
                associated_text_bytes(event.text.unwrap_or_default()),
                false,
            )));
        }
        Ok(Some((bytes, report_release)))
    }

    pub(crate) fn ime_commit_bytes(&self, text: &str) -> Vec<u8> {
        let flags = self.native.kitty_keyboard_flags();
        if flags.report_all_keys() && flags.report_associated_text() {
            associated_text_bytes(text)
        } else {
            self.text_bytes(text)
        }
    }
}

#[cfg(test)]
mod keyboard;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Key, MouseButton, Size};

    #[test]
    fn keys_focus_and_paste_read_ghostty_mode_state() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        let plain = Modifiers::default();
        assert_eq!(terminal.key_bytes(Key::Up, plain).unwrap(), b"\x1b[A");
        assert!(terminal.native.focus_bytes(true).unwrap().is_empty());
        assert_eq!(terminal.paste_bytes("a\r\nb"), b"a\rb");

        for chunk in b"\x1b[?1;1004;2004h".chunks(2) {
            terminal.write(chunk);
        }
        assert_eq!(terminal.key_bytes(Key::Up, plain).unwrap(), b"\x1bOA");
        assert_eq!(
            terminal
                .key_bytes(
                    Key::Tab,
                    Modifiers {
                        shift: true,
                        ..plain
                    }
                )
                .unwrap(),
            b"\x1b[Z"
        );
        assert_eq!(
            terminal
                .key_bytes(Key::Enter, Modifiers { alt: true, ..plain })
                .unwrap(),
            b"\x1b\r"
        );
        assert_eq!(
            terminal
                .key_bytes(
                    Key::ControlLetter {
                        letter: b'C',
                        scan: 46
                    },
                    Modifiers {
                        ctrl: true,
                        ..plain
                    }
                )
                .unwrap(),
            b"\x03"
        );
        assert_eq!(terminal.native.focus_bytes(true).unwrap(), b"\x1b[I");
        assert_eq!(terminal.native.focus_bytes(false).unwrap(), b"\x1b[O");
        assert_eq!(
            terminal.paste_bytes("a\n\x1bb\u{9b}c\x03d"),
            b"\x1b[200~a\nbcd\x1b[201~"
        );
    }

    #[test]
    fn native_mouse_encoder_respects_drag_modes_and_coordinates() {
        let mut terminal = Terminal::new(Size::new(40, 15).unwrap()).unwrap();
        let plain = Modifiers::default();
        let left = MouseButton::Left;
        assert!(
            terminal
                .mouse_bytes(MouseEvent::Press(left), 4, 2, plain, None)
                .unwrap()
                .is_empty()
        );
        terminal.write(b"\x1b[?1002;1006h");
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Press(left), 4, 2, plain, None)
                .unwrap(),
            b"\x1b[<0;5;3M"
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Release(left), 4, 2, plain, None)
                .unwrap(),
            b"\x1b[<0;5;3m"
        );
        assert!(
            terminal
                .mouse_bytes(MouseEvent::Move(None), 4, 2, plain, None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Move(Some(left)), 4, 2, plain, None)
                .unwrap(),
            b"\x1b[<32;5;3M"
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::WheelDown, 4, 2, plain, None)
                .unwrap(),
            b"\x1b[<65;5;3M"
        );
    }

    #[test]
    fn pixel_mouse_reports_use_actual_coordinates_or_the_known_cell_center() {
        let mut terminal = Terminal::new(Size::new(40, 15).unwrap()).unwrap();
        let plain = Modifiers::default();
        let event = MouseEvent::Press(MouseButton::Left);
        let pixels = MousePixels {
            x: 38,
            y: 41,
            cell_width: 8,
            cell_height: 16,
        };

        terminal.write(b"\x1b[?1002;1006h");
        assert_eq!(
            terminal
                .mouse_bytes(event, 4, 2, plain, Some(pixels))
                .unwrap(),
            b"\x1b[<0;5;3M"
        );
        terminal.write(b"\x1b[?1016h");
        assert!(terminal.native.modes().mouse_reporting);
        assert_eq!(
            terminal
                .mouse_bytes(event, 4, 2, plain, Some(pixels))
                .unwrap(),
            b"\x1b[<0;38;41M"
        );

        assert!(
            terminal
                .mouse_bytes(event, 4, 2, plain, None)
                .unwrap()
                .is_empty()
        );
        terminal.set_cell_size(8, 16);
        assert_eq!(
            terminal.mouse_bytes(event, 4, 2, plain, None).unwrap(),
            b"\x1b[<0;36;40M"
        );
    }

    #[test]
    fn trailing_escape_is_a_complete_key_only_when_win32_input_is_negotiated() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        let complete = "\x1b[15~";
        let mapped = format!("{complete}seq\x1b\x1b");
        assert_eq!(terminal.text_bytes(&mapped), mapped.as_bytes());
        terminal.set_win32_input(true);
        let escape = b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_";
        assert_eq!(terminal.text_bytes("\x1b"), escape);
        assert_eq!(terminal.text_bytes(complete), complete.as_bytes());
        assert_eq!(
            terminal.text_bytes(&mapped),
            [b"\x1b[15~seq".as_slice(), escape, escape].concat()
        );
    }

    #[test]
    fn win32_records_and_alternate_ctrl_space_preserve_conpty_workarounds() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        terminal.set_win32_input(true);
        assert_eq!(
            terminal.text_bytes("日"),
            b"\x1b[0;0;26085;1;0;1_\x1b[0;0;26085;0;0;1_"
        );
        assert_eq!(
            terminal.key_bytes(Key::Space, ctrl).unwrap(),
            b"\x1b[32;57;0;1;8;1_\x1b[32;57;0;0;8;1_"
        );
        terminal.write(b"\x1b[?1049h");
        assert_eq!(terminal.key_bytes(Key::Space, ctrl).unwrap(), b"\x1b[32;5u");
    }
}
