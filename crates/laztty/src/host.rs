mod actions;
#[cfg(test)]
mod chrome_tests;
#[cfg(test)]
mod clipboard_test;
pub(crate) mod compose;
pub(crate) mod copy_mode;
mod dispatch;
pub(crate) mod dividers;
pub(crate) mod dropped_files;
pub(crate) mod motion;
pub(crate) mod pointer;
pub(crate) mod split_motion;
mod taskbar;
pub(crate) mod webview;
pub(crate) mod win32;

pub(crate) use crate::gui::{Wake, WindowEvent};
pub(crate) use actions::{is_window_drag_chord, spawn_window};
pub(crate) use dispatch::WindowDispatch;
#[cfg(test)]
pub use dispatch::run;
pub(crate) use dispatch::run_connecting;
pub use win32::show_error;

use crate::session_server::NAMED_PANE_ENV;
use laztty_render::Renderer;

fn inherited_named_pane_env() -> &'static [&'static str] {
    if std::env::var_os("LAZTTY_SESSION_ID").is_some()
        && std::env::var_os("LAZTTY_PANE_ID").is_some()
    {
        &NAMED_PANE_ENV
    } else {
        &[]
    }
}

pub(crate) fn grid_for_client(renderer: &Renderer, w: u32, h: u32) -> (u16, u16) {
    let (cw, ch) = renderer.cell_size();
    let margins = renderer.card_inset() * 2;
    let w = w
        .saturating_sub(renderer.sidebar_width_for(w))
        .saturating_sub(margins);
    let h = h
        .saturating_sub(renderer.reserved_height())
        .saturating_sub(margins);
    (
        (w / cw).clamp(2, i16::MAX as u32) as u16,
        (h / ch).clamp(1, i16::MAX as u32) as u16,
    )
}
