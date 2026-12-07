use super::NativeTerminal;
use crate::{
    Key, Modes, Modifiers, MouseButton, MouseEvent, MousePixels,
    ghostty::{Terminal, check},
    input::{modified_space, paste_bytes, text_bytes, win32_key},
};
use anyhow::{Context, Result, ensure};
use ghostty_vt_rs_sys as vt;
use std::ptr::{NonNull, from_mut, from_ref, null, null_mut};

const BRACKETED_PASTE: u16 = 2004;
const FOCUS_REPORTING: u16 = 1004;

#[derive(Default)]
pub(super) struct Encoders {
    key: Option<Keyboard>,
    mouse: Option<Mouse>,
}

struct Handle<T> {
    pointer: NonNull<T>,
    free: unsafe extern "C" fn(*mut T),
}

impl<T> Handle<T> {
    fn new(
        allocate: unsafe extern "C" fn(*const vt::Allocator, *mut *mut T) -> vt::Result::Type,
        free: unsafe extern "C" fn(*mut T),
        context: &str,
    ) -> Result<Self> {
        let mut pointer = null_mut();
        // SAFETY: These constructors use the default allocator and a typed
        // out pointer. Each caller pairs the constructor with its destructor.
        check(unsafe { allocate(null(), &mut pointer) }, context)?;
        Ok(Self {
            pointer: NonNull::new(pointer)
                .with_context(|| format!("libghostty-vt returned no handle for {context}"))?,
            free,
        })
    }

    fn raw(&self) -> *mut T {
        self.pointer.as_ptr()
    }
}

impl<T> Drop for Handle<T> {
    fn drop(&mut self) {
        // SAFETY: The handle has one owner and was created by the constructor
        // paired with this destructor.
        unsafe { (self.free)(self.raw()) };
    }
}

struct Keyboard {
    encoder: Handle<vt::KeyEncoderImpl>,
    event: Handle<vt::KeyEventImpl>,
}

impl Keyboard {
    fn new() -> Result<Self> {
        Ok(Self {
            encoder: Handle::new(
                vt::ghostty_key_encoder_new,
                vt::ghostty_key_encoder_free,
                "create key encoder",
            )?,
            event: Handle::new(
                vt::ghostty_key_event_new,
                vt::ghostty_key_event_free,
                "create key event",
            )?,
        })
    }

    fn encode(&mut self, terminal: vt::Terminal, key: Key, mut mods: Modifiers) -> Result<Vec<u8>> {
        let (key, unshifted, text) = match key {
            Key::Up => (vt::Key::ARROW_UP, 0, &[][..]),
            Key::Down => (vt::Key::ARROW_DOWN, 0, &[][..]),
            Key::Left => (vt::Key::ARROW_LEFT, 0, &[][..]),
            Key::Right => (vt::Key::ARROW_RIGHT, 0, &[][..]),
            Key::Home => (vt::Key::HOME, 0, &[][..]),
            Key::End => (vt::Key::END, 0, &[][..]),
            Key::Insert => (vt::Key::INSERT, 0, &[][..]),
            Key::Delete => (vt::Key::DELETE, 0, &[][..]),
            Key::PageUp => (vt::Key::PAGE_UP, 0, &[][..]),
            Key::PageDown => (vt::Key::PAGE_DOWN, 0, &[][..]),
            Key::Function(n @ 1..=12) => (vt::Key::F1 + u32::from(n - 1), 0, &[][..]),
            Key::Function(_) => return Ok(Vec::new()),
            Key::Enter => (vt::Key::ENTER, 0, &[][..]),
            Key::Tab => (vt::Key::TAB, 0, &[][..]),
            Key::Backspace => (vt::Key::BACKSPACE, 0, &[][..]),
            Key::Escape => (vt::Key::ESCAPE, 0, &[][..]),
            Key::Space => (vt::Key::SPACE, u32::from(b' '), &b" "[..]),
            Key::ControlLetter { letter, .. } if letter.is_ascii_uppercase() => {
                let index = usize::from(letter - b'A');
                let letters = if mods.shift {
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"
                } else {
                    b"abcdefghijklmnopqrstuvwxyz"
                };
                mods.ctrl = true;
                (
                    vt::Key::A + index as u32,
                    u32::from(letter.to_ascii_lowercase()),
                    &letters[index..=index],
                )
            }
            Key::ControlLetter { .. } => return Ok(Vec::new()),
        };
        let encoder = self.encoder.raw();
        let event = self.event.raw();
        // SAFETY: Both handles are owned here and the borrowed terminal is
        // live for this call. Event text is one of the static byte literals.
        unsafe {
            check(
                vt::ghostty_key_encoder_set_from_terminal(encoder, terminal),
                "sync key modes",
            )?;
            check(
                vt::ghostty_key_event_set_action(event, vt::KeyAction::PRESS),
                "set key action",
            )?;
            check(vt::ghostty_key_event_set_key(event, key), "set key")?;
            check(
                vt::ghostty_key_event_set_mods(event, native_modifiers(mods)),
                "set key modifiers",
            )?;
            check(
                vt::ghostty_key_event_set_unshifted_codepoint(event, unshifted),
                "set key codepoint",
            )?;
            check(
                vt::ghostty_key_event_set_utf8(
                    event,
                    vt::String {
                        ptr: text.as_ptr(),
                        len: text.len(),
                    },
                ),
                "set key text",
            )?;
        }
        encode_bytes("encode key", |buffer, written| {
            // SAFETY: The reusable handles are live and the buffer is writable.
            unsafe {
                vt::ghostty_key_encoder_encode(
                    encoder,
                    event,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    written,
                )
            }
        })
    }
}

struct Mouse {
    encoder: Handle<vt::MouseEncoderImpl>,
    event: Handle<vt::MouseEventImpl>,
}

impl Mouse {
    fn new() -> Result<Self> {
        Ok(Self {
            encoder: Handle::new(
                vt::ghostty_mouse_encoder_new,
                vt::ghostty_mouse_encoder_free,
                "create mouse encoder",
            )?,
            event: Handle::new(
                vt::ghostty_mouse_event_new,
                vt::ghostty_mouse_event_free,
                "create mouse event",
            )?,
        })
    }

    fn encode(
        &mut self,
        terminal: vt::Terminal,
        size: (u16, u16),
        pointer: MouseEvent,
        pixels: MousePixels,
        mods: Modifiers,
    ) -> Result<Vec<u8>> {
        let mut geometry = vt::sized!(vt::MouseEncoderSize);
        geometry.cell_width = pixels.cell_width;
        geometry.cell_height = pixels.cell_height;
        geometry.screen_width = u32::from(size.0)
            .checked_mul(pixels.cell_width)
            .filter(|width| *width > 0)
            .context("invalid mouse width in pixels")?;
        geometry.screen_height = u32::from(size.1)
            .checked_mul(pixels.cell_height)
            .filter(|height| *height > 0)
            .context("invalid mouse height in pixels")?;
        let x = pixels.x.min(geometry.screen_width - 1);
        let y = pixels.y.min(geometry.screen_height - 1);
        let position = vt::MousePosition {
            x: x as f32,
            y: y as f32,
        };
        ensure!(
            f64::from(position.x) == f64::from(x)
                && f64::from(position.y) == f64::from(y)
                && x <= i32::MAX as u32
                && y <= i32::MAX as u32,
            "mouse position cannot be represented by libghostty-vt"
        );
        let button = |button| match button {
            MouseButton::Left => vt::MouseButton::LEFT,
            MouseButton::Middle => vt::MouseButton::MIDDLE,
            MouseButton::Right => vt::MouseButton::RIGHT,
        };
        let (action, button) = match pointer {
            MouseEvent::Press(mouse) => (vt::MouseAction::PRESS, Some(button(mouse))),
            MouseEvent::Release(mouse) => (vt::MouseAction::RELEASE, Some(button(mouse))),
            MouseEvent::Move(mouse) => (vt::MouseAction::MOTION, mouse.map(button)),
            MouseEvent::WheelUp => (vt::MouseAction::PRESS, Some(vt::MouseButton::FOUR)),
            MouseEvent::WheelDown => (vt::MouseAction::PRESS, Some(vt::MouseButton::FIVE)),
        };
        let any_button = matches!(pointer, MouseEvent::Move(Some(_)));
        let encoder = self.encoder.raw();
        let event = self.event.raw();
        // SAFETY: Every option copies its declared type. The handles and
        // synchronized terminal remain live throughout encoding.
        unsafe {
            check(
                vt::ghostty_mouse_encoder_set_from_terminal(encoder, terminal),
                "sync mouse modes",
            )?;
            check(
                vt::ghostty_mouse_encoder_set(
                    encoder,
                    vt::MouseEncoderOption::SIZE,
                    from_ref(&geometry).cast(),
                ),
                "set mouse geometry",
            )?;
            check(
                vt::ghostty_mouse_encoder_set(
                    encoder,
                    vt::MouseEncoderOption::ANY_BUTTON_PRESSED,
                    from_ref(&any_button).cast(),
                ),
                "set mouse press state",
            )?;
            check(
                vt::ghostty_mouse_event_set_action(event, action),
                "set mouse action",
            )?;
            check(
                match button {
                    Some(button) => vt::ghostty_mouse_event_set_button(event, button),
                    None => vt::ghostty_mouse_event_clear_button(event),
                },
                "set mouse button",
            )?;
            check(
                vt::ghostty_mouse_event_set_mods(event, native_modifiers(mods)),
                "set mouse modifiers",
            )?;
            check(
                vt::ghostty_mouse_event_set_position(event, position),
                "set mouse position",
            )?;
        }
        encode_bytes("encode mouse event", |buffer, written| {
            // SAFETY: The reusable handles are live and the buffer is writable.
            unsafe {
                vt::ghostty_mouse_encoder_encode(
                    encoder,
                    event,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    written,
                )
            }
        })
    }
}

fn native_modifiers(mods: Modifiers) -> vt::Mods {
    (u16::from(mods.shift) * vt::MODS_SHIFT)
        | (u16::from(mods.alt) * vt::MODS_ALT)
        | (u16::from(mods.ctrl) * vt::MODS_CTRL)
}

fn encode_bytes(
    context: &str,
    encode: impl FnOnce(&mut [u8], &mut usize) -> vt::Result::Type,
) -> Result<Vec<u8>> {
    // Both native encoders document a 128-byte buffer for normal events.
    // These events carry no text beyond one ASCII character or key code.
    let mut buffer = [0; 128];
    let mut length = 0;
    check(encode(&mut buffer, &mut length), context)?;
    ensure!(
        length <= buffer.len(),
        "libghostty-vt returned an invalid input length"
    );
    Ok(buffer[..length].to_vec())
}

impl NativeTerminal {
    fn mode(&self, id: u16) -> bool {
        // DEC mode identifiers leave the ANSI bit (bit 15) unset.
        let mut mode = vt::TerminalModeConfig {
            mode: id,
            value: false,
        };
        // SAFETY: MODE takes a TerminalModeConfig for both input and output.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::MODE,
                from_mut(&mut mode).cast(),
            )
        };
        status == vt::Result::SUCCESS && mode.value
    }

    fn mouse_reporting(&self) -> bool {
        let mut enabled = false;
        // SAFETY: MOUSE_TRACKING writes bool.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::MOUSE_TRACKING,
                from_mut(&mut enabled).cast(),
            )
        };
        status == vt::Result::SUCCESS && enabled
    }

    fn disambiguates_keys(&self) -> bool {
        let mut flags: vt::KittyKeyFlags = 0;
        // SAFETY: KITTY_KEYBOARD_FLAGS writes a GhosttyKittyKeyFlags byte.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::KITTY_KEYBOARD_FLAGS,
                from_mut(&mut flags).cast(),
            )
        };
        status == vt::Result::SUCCESS && flags & vt::KITTY_KEY_DISAMBIGUATE != 0
    }
}

impl Terminal {
    pub(crate) fn modes(&self) -> Modes {
        Modes {
            app_cursor: self.native.mode(1),
            bracketed_paste: self.native.mode(BRACKETED_PASTE),
            alternate_screen: self.alternate(),
            alternate_scroll: self.native.mode(1007),
            focus_reporting: self.native.mode(FOCUS_REPORTING),
            mouse_reporting: self.native.mouse_reporting(),
        }
    }

    pub(crate) fn set_win32_input(&mut self, enabled: bool) {
        self.native.set_win32_input(enabled);
    }

    pub(crate) fn take_events(&mut self) -> Vec<super::NativeEvent> {
        self.native.take_events()
    }

    pub(crate) fn key_bytes(&mut self, key: Key, mods: Modifiers) -> Result<Vec<u8>> {
        let win32 = self.native.win32_input();
        // ConPTY drops a Ctrl+Space NUL in VT input mode. Preserve the
        // disambiguated chord for full-screen apps and console input otherwise.
        if matches!(key, Key::Space)
            && mods.ctrl
            && (self.native.disambiguates_keys() || (win32 && self.alternate()))
        {
            return Ok(modified_space(mods));
        }
        if win32 {
            return Ok(win32_key(key, mods));
        }
        let handle = self.native.raw();
        let encoder = match &mut self.native.encoders.key {
            Some(encoder) => encoder,
            slot => slot.insert(Keyboard::new()?),
        };
        encoder.encode(handle, key, mods)
    }

    pub(crate) fn mouse_bytes(
        &mut self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
    ) -> Result<Vec<u8>> {
        self.mouse_bytes_at(event, col, row, mods, None)
    }

    pub(crate) fn mouse_bytes_at(
        &mut self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: Option<MousePixels>,
    ) -> Result<Vec<u8>> {
        if !self.native.mouse_reporting() {
            return Ok(Vec::new());
        }
        let (cell_width, cell_height) = self.native.effects().cell_size.get();
        let pixels = match pixels {
            Some(pixels) => pixels,
            None if cell_width > 0 && cell_height > 0 => MousePixels {
                x: u32::from(col)
                    .saturating_mul(cell_width)
                    .saturating_add(cell_width / 2),
                y: u32::from(row)
                    .saturating_mul(cell_height)
                    .saturating_add(cell_height / 2),
                cell_width,
                cell_height,
            },
            // A cell-only caller without any pixel geometry cannot represent
            // this negotiated format. Callers with real geometry always can.
            None if self.native.mode(1016) => return Ok(Vec::new()),
            None => MousePixels {
                x: u32::from(col),
                y: u32::from(row),
                cell_width: 1,
                cell_height: 1,
            },
        };
        let size = self.grid_size();
        let handle = self.native.raw();
        let encoder = match &mut self.native.encoders.mouse {
            Some(encoder) => encoder,
            slot => slot.insert(Mouse::new()?),
        };
        encoder.encode(handle, size, event, pixels, mods)
    }

    pub(crate) fn set_cell_size(&mut self, width: u32, height: u32) {
        self.native
            .effects()
            .cell_size
            .set(if width > 0 && height > 0 {
                (width, height)
            } else {
                (0, 0)
            });
    }

    pub(crate) fn focus_bytes(&self, focused: bool) -> Result<Vec<u8>> {
        if !self.native.mode(FOCUS_REPORTING) {
            return Ok(Vec::new());
        }
        let event = if focused {
            vt::FocusEvent::GAINED
        } else {
            vt::FocusEvent::LOST
        };
        encode_bytes("encode focus event", |buffer, written| {
            // SAFETY: Focus takes a known tag and live writable output storage.
            unsafe { vt::ghostty_focus_encode(event, buffer.as_mut_ptr(), buffer.len(), written) }
        })
    }

    pub(crate) fn text_bytes(&self, text: &str) -> Vec<u8> {
        text_bytes(text, self.native.win32_input())
    }

    pub(crate) fn paste_bytes(&self, text: &str) -> Vec<u8> {
        paste_bytes(
            text,
            self.native.mode(BRACKETED_PASTE),
            self.native.win32_input(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn keys_focus_and_paste_read_ghostty_mode_state() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        let plain = Modifiers::default();
        assert_eq!(terminal.key_bytes(Key::Up, plain).unwrap(), b"\x1b[A");
        assert!(terminal.focus_bytes(true).unwrap().is_empty());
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
        assert_eq!(terminal.focus_bytes(true).unwrap(), b"\x1b[I");
        assert_eq!(terminal.focus_bytes(false).unwrap(), b"\x1b[O");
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
                .mouse_bytes(MouseEvent::Press(left), 4, 2, plain)
                .unwrap()
                .is_empty()
        );
        terminal.write(b"\x1b[?1002;1006h");
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Press(left), 4, 2, plain)
                .unwrap(),
            b"\x1b[<0;5;3M"
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Release(left), 4, 2, plain)
                .unwrap(),
            b"\x1b[<0;5;3m"
        );
        assert!(
            terminal
                .mouse_bytes(MouseEvent::Move(None), 4, 2, plain)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::Move(Some(left)), 4, 2, plain)
                .unwrap(),
            b"\x1b[<32;5;3M"
        );
        assert_eq!(
            terminal
                .mouse_bytes(MouseEvent::WheelDown, 4, 2, plain)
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
                .mouse_bytes_at(event, 4, 2, plain, Some(pixels))
                .unwrap(),
            b"\x1b[<0;5;3M"
        );
        terminal.write(b"\x1b[?1016h");
        assert!(terminal.modes().mouse_reporting);
        assert_eq!(
            terminal
                .mouse_bytes_at(event, 4, 2, plain, Some(pixels))
                .unwrap(),
            b"\x1b[<0;38;41M"
        );

        assert!(terminal.mouse_bytes(event, 4, 2, plain).unwrap().is_empty());
        terminal.set_cell_size(8, 16);
        assert_eq!(
            terminal.mouse_bytes(event, 4, 2, plain).unwrap(),
            b"\x1b[<0;36;40M"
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
