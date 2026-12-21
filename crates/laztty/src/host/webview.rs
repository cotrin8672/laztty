pub(crate) mod input;
pub(crate) mod placement;
use crate::session_wire::PlacementSize;
#[cfg(test)]
use crate::webview::Placement;
use crate::{watch::PathWatcher, webview::WebView};
use anyhow::Result;
#[cfg(test)]
use input::*;
#[cfg(test)]
use laztty_render::GridPlacement;
use laztty_session::PaneId;
#[cfg(test)]
use laztty_session::{PanePlacement, PaneRect};
use laztty_terminal_api::MouseButton;
#[cfg(test)]
use placement::*;
#[cfg(test)]
use windows::Win32::Foundation::RECT;
#[cfg(test)]
use windows_sys::Win32::Foundation::POINT;
#[cfg(test)]
use winit::event::MouseScrollDelta;

pub(crate) struct PaneWebView {
    pub(crate) owner: PaneId,
    pub(crate) assets: Option<PathWatcher>,
    pub(crate) view: Option<WebView>,
    pub(crate) buttons: u32,
}

impl PaneWebView {
    pub(crate) fn new(owner: PaneId) -> Self {
        Self {
            owner,
            assets: None,
            view: None,
            buttons: 0,
        }
    }

    pub(crate) fn cancel_buttons(&mut self) -> Result<()> {
        let mut buttons = std::mem::take(&mut self.buttons);
        if let Some(view) = &self.view {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, up) = input::button_message(button);
                if buttons & mask != 0 {
                    buttons &= !mask;
                    // End the drag outside the viewport to avoid a click on capture loss.
                    view.mouse(up, buttons, 0, -1, -1)?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) struct WebViewCells {
    pub(crate) owner: PaneId,
    pub(crate) origin: (i32, i32),
    pub(crate) displacement: u32,
    pub(crate) size: PlacementSize,
}

#[cfg(test)]
mod tests;
