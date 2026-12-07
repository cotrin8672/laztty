use super::Handle;
use crate::{
    Key, KeyAction, Modifiers, PhysicalKey, PhysicalKeyEvent,
    ghostty::{Terminal, check},
    input::{associated_text_bytes, modified_space, win32_key},
};
use anyhow::{Result, ensure};
use ghostty_vt_rs_sys as vt;
use std::ptr::null;

#[cfg(test)]
mod tests;

pub(super) struct Keyboard {
    encoder: Handle<vt::KeyEncoderImpl>,
    event: Option<Handle<vt::KeyEventImpl>>,
}

impl Keyboard {
    fn new() -> Result<Self> {
        Ok(Self {
            encoder: Handle::new(
                vt::ghostty_key_encoder_new,
                vt::ghostty_key_encoder_free,
                "create key encoder",
            )?,
            event: None,
        })
    }

    fn encode(&mut self, terminal: vt::Terminal, input: PhysicalKeyEvent<'_>) -> Result<Vec<u8>> {
        // Keep the native event local until its borrowed text is detached.
        // An error before detaching drops the event while the text is live.
        let event = match self.event.take() {
            Some(event) => event,
            None => Handle::new(
                vt::ghostty_key_event_new,
                vt::ghostty_key_event_free,
                "create key event",
            )?,
        };
        let encoder = self.encoder.raw();
        let raw_event = event.raw();
        let action = match input.action {
            KeyAction::Press => vt::KeyAction::PRESS,
            KeyAction::Repeat => vt::KeyAction::REPEAT,
            KeyAction::Release => vt::KeyAction::RELEASE,
        };
        let unshifted = input.unshifted.filter(|&ch| key_text_character(ch));
        let text = input
            .text
            .filter(|text| text.chars().all(key_text_character))
            .unwrap_or_default();
        // SAFETY: The local event and encoder handles are live. The encoder
        // copies modes from the synchronized terminal. Ghostty borrows the text
        // only until we clear it below or destroy the event on an error.
        unsafe {
            check(
                vt::ghostty_key_encoder_set_from_terminal(encoder, terminal),
                "sync key modes",
            )?;
            check(
                vt::ghostty_key_event_set_action(raw_event, action),
                "set key action",
            )?;
            check(
                vt::ghostty_key_event_set_key(raw_event, input.key),
                "set key",
            )?;
            check(
                vt::ghostty_key_event_set_mods(raw_event, input.modifiers.native()),
                "set key modifiers",
            )?;
            check(
                vt::ghostty_key_event_set_consumed_mods(
                    raw_event,
                    input.consumed_modifiers.native(),
                ),
                "set consumed key modifiers",
            )?;
            check(
                vt::ghostty_key_event_set_composing(raw_event, input.composing),
                "set key composition state",
            )?;
            check(
                vt::ghostty_key_event_set_unshifted_codepoint(
                    raw_event,
                    unshifted.map_or(0, u32::from),
                ),
                "set key codepoint",
            )?;
            check(
                vt::ghostty_key_event_set_utf8(
                    raw_event,
                    vt::String {
                        ptr: text.as_ptr(),
                        len: text.len(),
                    },
                ),
                "set key text",
            )?;
        }
        let encoded = encode_key_bytes(|buffer, written| {
            // SAFETY: Both handles and the event's UTF-8 are live, and the
            // buffer describes writable storage for the supplied capacity.
            unsafe {
                vt::ghostty_key_encoder_encode(
                    encoder,
                    raw_event,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    written,
                )
            }
        });
        // SAFETY: An empty GhosttyString clears the borrowed text and its
        // pointer is ignored. The event still has a live owning handle.
        check(
            unsafe {
                vt::ghostty_key_event_set_utf8(
                    raw_event,
                    vt::String {
                        ptr: null(),
                        len: 0,
                    },
                )
            },
            "clear key text",
        )?;
        self.event = Some(event);
        encoded
    }
}

fn key_text_character(ch: char) -> bool {
    !ch.is_control() && !(cfg!(target_os = "macos") && ('\u{f700}'..='\u{f8ff}').contains(&ch))
}

fn encode_key_bytes(
    mut encode: impl FnMut(&mut [u8], &mut usize) -> vt::Result::Type,
) -> Result<Vec<u8>> {
    let mut stack = [0; 128];
    let mut length = 0;
    let status = encode(&mut stack, &mut length);
    if status == vt::Result::OUT_OF_SPACE {
        ensure!(
            length > stack.len(),
            "libghostty-vt returned an invalid key size"
        );
        let mut heap = Vec::new();
        heap.try_reserve_exact(length)?;
        heap.resize(length, 0);
        check(encode(&mut heap, &mut length), "encode key")?;
        ensure!(
            length <= heap.len(),
            "libghostty-vt returned an invalid key length"
        );
        heap.truncate(length);
        return Ok(heap);
    }
    check(status, "encode key")?;
    ensure!(
        length <= stack.len(),
        "libghostty-vt returned an invalid key length"
    );
    Ok(stack[..length].to_vec())
}

impl Terminal {
    fn encode_key(&mut self, event: PhysicalKeyEvent<'_>) -> Result<Vec<u8>> {
        let handle = self.native.raw();
        let encoder = match &mut self.native.encoders.key {
            Some(encoder) => encoder,
            slot => slot.insert(Keyboard::new()?),
        };
        encoder.encode(handle, event)
    }

    pub(crate) fn key_bytes(&mut self, key: Key, mods: Modifiers) -> Result<Vec<u8>> {
        let win32 = self.native.win32_input();
        // ConPTY drops a Ctrl+Space NUL in VT input mode. Preserve the
        // disambiguated chord for full-screen apps and console input otherwise.
        if matches!(key, Key::Space)
            && mods.ctrl
            && (self.kitty_keyboard_flags().disambiguate() || (win32 && self.alternate()))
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
            Key::Function(n @ 1..=12) => PhysicalKey::F1 + u32::from(n - 1),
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
                PhysicalKey::A + index as u32
            }
            Key::ControlLetter { .. } => return Ok(Vec::new()),
        };
        self.encode_key(event)
    }

    /// Returns no encoded event while the terminal uses legacy input.
    pub(crate) fn physical_key_bytes(
        &mut self,
        event: PhysicalKeyEvent<'_>,
    ) -> Result<Option<(Vec<u8>, bool)>> {
        let flags = self.kitty_keyboard_flags();
        if flags.is_empty() {
            return Ok(None);
        }
        let bytes = self.encode_key(event)?;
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
        let flags = self.kitty_keyboard_flags();
        if flags.report_all_keys() && flags.report_associated_text() {
            associated_text_bytes(text)
        } else {
            self.text_bytes(text)
        }
    }
}
