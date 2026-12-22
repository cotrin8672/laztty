use laztty_terminal_api::{MouseButton, MousePixels};
use rune_window::{dpi::PhysicalPosition, event::MouseButton as RuneButton};
use windows_sys::Win32::Foundation::POINT;

pub(crate) fn client_point(position: PhysicalPosition<f64>) -> POINT {
    POINT {
        x: position.x.floor() as i32,
        y: position.y.floor() as i32,
    }
}

pub(crate) fn terminal_button(button: RuneButton) -> Option<MouseButton> {
    Some(match button {
        RuneButton::Left => MouseButton::Left,
        RuneButton::Middle => MouseButton::Middle,
        RuneButton::Right => MouseButton::Right,
        _ => return None,
    })
}

pub(crate) fn mouse_pixels(
    (x, y): (i64, i64),
    (cell_width, cell_height): (u32, u32),
) -> MousePixels {
    MousePixels {
        x: u32::try_from(x.max(0)).unwrap_or(u32::MAX),
        y: u32::try_from(y.max(0)).unwrap_or(u32::MAX),
        cell_width,
        cell_height,
    }
}

pub(crate) fn drag_scroll(y: i64, pane_top: i64, pane_end: i64, ch: i64) -> i32 {
    let amount = if y < pane_top {
        1 + (pane_top - y - 1) / ch
    } else if y >= pane_end {
        -1 - (y - pane_end) / ch
    } else {
        0
    };
    amount.clamp(-20, 20) as i32
}

pub(super) fn fraction_pixels(fraction: f64, cell_height: u32) -> u32 {
    #[expect(clippy::cast_sign_loss, reason = "clamped to non-negative cell pixels")]
    let pixels = (fraction * f64::from(cell_height))
        .round()
        .clamp(0., f64::from(cell_height.saturating_sub(1))) as u32;
    pixels
}

pub(crate) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}

#[cfg(test)]
mod tests;
