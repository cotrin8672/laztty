use super::NativeTerminal;
use crate::{
    KeyAction, KeyModifiers, Modes, Modifiers, MouseButton, MouseEvent, MousePixels,
    PhysicalKeyEvent,
};
use anyhow::{Context, Result, ensure};
use libghostty_vt::{
    Terminal, focus,
    key::{self, Key},
    mode::{Kind, Mode},
    mouse,
};

#[derive(Default)]
pub(super) struct Encoders {
    key: Option<(key::Encoder<'static>, key::Event<'static>)>,
    mouse: Option<Mouse>,
}

struct Mouse {
    encoder: mouse::Encoder<'static>,
    event: mouse::Event<'static>,
}

impl Mouse {
    fn new() -> Result<Self> {
        Ok(Self {
            encoder: mouse::Encoder::new()?,
            event: mouse::Event::new()?,
        })
    }

    fn encode(
        &mut self,
        terminal: &Terminal<'_>,
        size: (u16, u16),
        pointer: MouseEvent,
        pixels: MousePixels,
        mods: Modifiers,
    ) -> Result<Vec<u8>> {
        let geometry = mouse::EncoderSize {
            cell_width: pixels.cell_width,
            cell_height: pixels.cell_height,
            screen_width: u32::from(size.0)
                .checked_mul(pixels.cell_width)
                .filter(|width| *width > 0)
                .context("invalid mouse width in pixels")?,
            screen_height: u32::from(size.1)
                .checked_mul(pixels.cell_height)
                .filter(|height| *height > 0)
                .context("invalid mouse height in pixels")?,
            ..Default::default()
        };
        let x = pixels.x.min(geometry.screen_width - 1);
        let y = pixels.y.min(geometry.screen_height - 1);
        let position = mouse::Position {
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
            MouseButton::Left => mouse::Button::Left,
            MouseButton::Middle => mouse::Button::Middle,
            MouseButton::Right => mouse::Button::Right,
        };
        use mouse::Action::{Motion, Press, Release};
        let (action, button) = match pointer {
            MouseEvent::Press(mouse) => (Press, Some(button(mouse))),
            MouseEvent::Release(mouse) => (Release, Some(button(mouse))),
            MouseEvent::Move(mouse) => (Motion, mouse.map(button)),
            MouseEvent::WheelUp => (Press, Some(mouse::Button::Four)),
            MouseEvent::WheelDown => (Press, Some(mouse::Button::Five)),
        };
        self.encoder
            .set_options_from_terminal(terminal)
            .set_size(geometry)?
            .set_any_button_pressed(matches!(pointer, MouseEvent::Move(Some(_))));
        self.event
            .set_action(action)
            .set_button(button)
            .set_mods(crate::input::native_mods(KeyModifiers::from(mods)))
            .set_position(position);
        let mut encoded = Vec::with_capacity(64);
        self.encoder.encode_to_vec(&self.event, &mut encoded)?;
        Ok(encoded)
    }
}

fn key_text_character(ch: char) -> bool {
    !ch.is_control() && !(cfg!(target_os = "macos") && ('\u{f700}'..='\u{f8ff}').contains(&ch))
}

impl NativeTerminal {
    pub fn encode_key(&mut self, input: PhysicalKeyEvent<'_>) -> Result<Vec<u8>> {
        let (encoder, event) = match &mut self.encoders.key {
            Some(key) => key,
            slot => slot.insert((key::Encoder::new()?, key::Event::new()?)),
        };
        let action = match input.action {
            KeyAction::Press => key::Action::Press,
            KeyAction::Repeat => key::Action::Repeat,
            KeyAction::Release => key::Action::Release,
        };
        let unshifted = input
            .unshifted
            .filter(|&ch| key_text_character(ch))
            .unwrap_or('\0');
        let text = input
            .text
            .filter(|text| text.chars().all(key_text_character));
        encoder.set_options_from_terminal(&self.inner);
        event
            .set_action(action)
            .set_key(crate::physical_key::native(input.key).unwrap_or(Key::Unidentified))
            .set_mods(crate::input::native_mods(input.modifiers))
            .set_consumed_mods(crate::input::native_mods(input.consumed_modifiers))
            .set_composing(input.composing)
            .set_unshifted_codepoint(unshifted)
            .set_utf8(text);
        let mut encoded = Vec::with_capacity(128);
        encoder.encode_to_vec(event, &mut encoded)?;
        Ok(encoded)
    }

    fn mode(&self, mode: Mode) -> bool {
        self.inner.mode(mode).unwrap_or(false)
    }

    pub fn modes(&self) -> Modes {
        Modes {
            app_cursor: self.mode(Mode::DECCKM),
            bracketed_paste: self.bracketed_paste(),
            alternate_screen: self.alternate(),
            alternate_scroll: self.mode(Mode::new(1007, Kind::Dec)),
            focus_reporting: self.mode(Mode::FOCUS_EVENT),
            mouse_reporting: self.inner.is_mouse_tracking().unwrap_or(false),
        }
    }

    pub fn mouse_bytes(
        &mut self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: Option<MousePixels>,
    ) -> Result<Vec<u8>> {
        if !self.inner.is_mouse_tracking().unwrap_or(false) {
            return Ok(Vec::new());
        }
        let (cell_width, cell_height) = self.effects().cell_size;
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
            None if self.mode(Mode::new(1016, Kind::Dec)) => return Ok(Vec::new()),
            None => MousePixels {
                x: col.into(),
                y: row.into(),
                cell_width: 1,
                cell_height: 1,
            },
        };
        let size = self.grid_size();
        let encoder = match &mut self.encoders.mouse {
            Some(encoder) => encoder,
            slot => slot.insert(Mouse::new()?),
        };
        encoder.encode(&self.inner, size, event, pixels, mods)
    }

    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.effects_mut().cell_size = if width > 0 && height > 0 {
            (width, height)
        } else {
            (0, 0)
        };
    }

    pub fn focus_bytes(&self, focused: bool) -> Result<Vec<u8>> {
        if !self.mode(Mode::FOCUS_EVENT) {
            return Ok(Vec::new());
        }
        let event = if focused {
            focus::Event::Gained
        } else {
            focus::Event::Lost
        };
        let mut bytes = [0; 16];
        let len = event.encode(&mut bytes)?;
        Ok(bytes[..len].to_vec())
    }

    pub fn bracketed_paste(&self) -> bool {
        self.mode(Mode::BRACKETED_PASTE)
    }
}
