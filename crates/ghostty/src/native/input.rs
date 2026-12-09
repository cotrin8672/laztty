mod keyboard;

use super::NativeTerminal;
use crate::{KeyModifiers, Modes, Modifiers, MouseButton, MouseEvent, MousePixels, check};
use anyhow::{Context, Result, ensure};
use ghostty_vt_rs_sys as vt;
use keyboard::Keyboard;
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
                vt::ghostty_mouse_event_set_mods(event, KeyModifiers::from(mods).native()),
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

fn encode_bytes(
    context: &str,
    encode: impl FnOnce(&mut [u8], &mut usize) -> vt::Result::Type,
) -> Result<Vec<u8>> {
    // Focus and mouse reports contain only fixed delimiters and bounded
    // numbers, so they fit without a buffer resize.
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
    pub(super) fn mode(&self, id: u16) -> bool {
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
}

impl NativeTerminal {
    pub fn modes(&self) -> Modes {
        Modes {
            app_cursor: self.mode(1),
            bracketed_paste: self.mode(BRACKETED_PASTE),
            alternate_screen: self.alternate(),
            alternate_scroll: self.mode(1007),
            focus_reporting: self.mode(FOCUS_REPORTING),
            mouse_reporting: self.mouse_reporting(),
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
        if !self.mouse_reporting() {
            return Ok(Vec::new());
        }
        let (cell_width, cell_height) = self.effects().cell_size.get();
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
            None if self.mode(1016) => return Ok(Vec::new()),
            None => MousePixels {
                x: u32::from(col),
                y: u32::from(row),
                cell_width: 1,
                cell_height: 1,
            },
        };
        let size = self.grid_size();
        let handle = self.raw();
        let encoder = match &mut self.encoders.mouse {
            Some(encoder) => encoder,
            slot => slot.insert(Mouse::new()?),
        };
        encoder.encode(handle, size, event, pixels, mods)
    }

    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.effects().cell_size.set(if width > 0 && height > 0 {
            (width, height)
        } else {
            (0, 0)
        });
    }

    pub fn focus_bytes(&self, focused: bool) -> Result<Vec<u8>> {
        if !self.mode(FOCUS_REPORTING) {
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

    pub fn bracketed_paste(&self) -> bool {
        self.mode(BRACKETED_PASTE)
    }
}
