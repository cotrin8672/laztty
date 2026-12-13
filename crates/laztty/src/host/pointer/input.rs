mod routing;
mod terminal;

use super::PointerInput;
use crate::chrome::ChromeHit;
use crate::host::{Host, dividers};
use anyhow::Result;
use laztty_core::MouseButton;
use laztty_session::Direction;
use routing::{Body, Capture, Drag, Layers, Surface};
use windows_sys::Win32::Foundation::POINT;
use winit::{event::ElementState, window::CursorIcon};

impl Host {
    pub(super) fn pointer_input(&mut self, input: PointerInput) -> Result<()> {
        // Winit buttons and wheel events use the last CursorMoved position.
        let Some(pt) = self.pointer.position() else {
            return Ok(());
        };
        if self.wheel.is_scroll_pending()
            && self.split_transition.is_none()
            && matches!(input, PointerInput::Button(..))
        {
            self.paint()?;
            if self.wheel.is_scroll_pending() {
                return Ok(());
            }
        }
        // Stage 1: Active divider/sidebar drag capture and chrome button release.
        if self.dispatch_active_capture(input, pt)? {
            return Ok(());
        }
        // Stage 2: Chrome, WebView, divider, and pane hit-testing/routing.
        let Some(known_body_cell) = self.route_pointer_target(input, pt)? else {
            return Ok(());
        };
        // Stage 3: Active terminal cell interaction (hover, overlay, wheel, DnD, mouse, selection).
        self.handle_terminal_pointer(input, pt, known_body_cell)
    }

    fn dispatch_active_capture(&mut self, input: PointerInput, pt: POINT) -> Result<bool> {
        let capture = routing::capture(input, &self.pointer, || {
            if self.chrome.covers(pt) {
                return None;
            }
            dividers::sidebar_grab_at(&self.renderer, self.size.0, self.size.2, pt.x)
        });
        match capture {
            Capture::Split(split, drag) => match drag {
                Drag::Move => self.move_split(pt, split)?,
                Drag::Finish => self.pointer.finish_split_drag(),
                Drag::Ignore => (),
            },
            Capture::Sidebar(grab, drag) => {
                self.window.set_cursor(CursorIcon::ColResize);
                match drag {
                    Drag::Move => {
                        if dividers::drag_sidebar(&mut self.renderer, self.size.0, pt.x, grab) {
                            self.relayout_sessions()?;
                            self.invalidate();
                        }
                    }
                    Drag::Finish => self.pointer.finish_sidebar_drag(),
                    Drag::Ignore => (),
                }
            }
            Capture::Edge(grab) => {
                self.webview_pointer_left();
                if self.pointer.clear_hover() {
                    self.invalidate();
                }
                self.window.set_cursor(CursorIcon::ColResize);
                if matches!(
                    input,
                    PointerInput::Button(ElementState::Pressed, MouseButton::Left)
                ) {
                    self.cancel_pointer();
                    self.pointer.start_sidebar_drag(grab);
                }
            }
            Capture::ReleaseChrome => {
                let Some(button) = self.chrome.release(
                    self.pointer.is_inside().then_some(pt),
                    std::time::Instant::now(),
                ) else {
                    return Ok(false);
                };
                if let Some(button) = button {
                    self.taskbar_order_pending = true;
                    crate::chrome::press_window_button(&self.window, self.hwnd, button);
                }
                self.invalidate();
            }
            Capture::Continue => return Ok(false),
        }
        Ok(true)
    }

    fn route_pointer_target(
        &mut self,
        input: PointerInput,
        pt: POINT,
    ) -> Result<Option<Option<(u16, i32)>>> {
        let layers = routing::layers(&self.pointer, || {
            let hit = self.chrome.hit(pt);
            let covered = self.chrome.covers(pt);
            Layers {
                hit,
                covered,
                webview_capture: hit.is_none() && covered && self.webviews.has_capture(),
            }
        });
        match routing::surface(input, layers, || self.webview_pointer(input, pt))? {
            Surface::Terminal => Ok(Some(None)),
            Surface::WebView => Ok(None),
            Surface::Chrome(hit) => {
                self.webview_pointer_left();
                if self.pointer.clear_hover() {
                    self.invalidate();
                }
                match (hit, input) {
                    (
                        ChromeHit::Tab(tab),
                        PointerInput::Button(ElementState::Pressed, MouseButton::Left),
                    ) => self.activate_tab(tab)?,
                    (ChromeHit::Tab(_), PointerInput::Wheel(ticks)) => {
                        self.activate_tab(self.session.relative_tab(-ticks))?
                    }
                    (
                        ChromeHit::Button(button),
                        PointerInput::Button(ElementState::Pressed, MouseButton::Left),
                    ) => self.chrome.press(button),
                    (_, PointerInput::Move) => {
                        if let Some(icon) =
                            crate::window_state::chrome_cursor_icon(Some(hit), false)
                        {
                            self.window.set_cursor(icon);
                        }
                    }
                    _ => (),
                }
                Ok(None)
            }
            Surface::Covered => {
                self.webview_pointer_left();
                if self.pointer.clear_hover() {
                    self.invalidate();
                }
                if let Some(icon) = crate::window_state::chrome_cursor_icon(None, true) {
                    self.window.set_cursor(icon);
                }
                Ok(None)
            }
            Surface::Body => self.route_body(input, pt),
        }
    }

    fn route_body(&mut self, input: PointerInput, pt: POINT) -> Result<Option<Option<(u16, i32)>>> {
        match routing::body(
            input,
            self.split_at_pointer(pt),
            || self.pane_at_pointer(pt),
            || self.session.active_id(),
        ) {
            Body::Split(split) => {
                if self.pointer.clear_hover() {
                    self.invalidate();
                }
                self.window.set_cursor(match split.direction {
                    Direction::Right => CursorIcon::ColResize,
                    _ => CursorIcon::RowResize,
                });
                if matches!(
                    input,
                    PointerInput::Button(ElementState::Pressed, MouseButton::Left)
                ) {
                    self.cancel_pointer();
                    self.pointer.start_split_drag(split);
                }
            }
            Body::Activate(id) => {
                self.activate_pane(id)?;
                return Ok(Some(None));
            }
            Body::Wheel(pane, col, ticks) => {
                let (row, pixels) = self.mouse_position(pt, pane.id, pane.rect);
                self.terminal_wheel(pane.id, pt, (col, row, pixels), ticks)?;
            }
            Body::Hover(id, local) => {
                let hovered_changed = self.pointer.set_hover(Some(id), Some(local));
                let link = self.session.session(id).is_some_and(|session| {
                    !session.modes().mouse_reporting
                        && session.link_target_at(local.0, local.1).is_some()
                });
                self.window.set_cursor(if link {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Text
                });
                if hovered_changed {
                    self.invalidate();
                }
            }
            Body::Terminal(cell) => return Ok(Some(cell)),
            Body::Outside => {
                if matches!(input, PointerInput::Button(ElementState::Pressed, _))
                    && let Some(split) = self.presented_split.as_ref()
                    && let Some(id) = split.retained_source_at((pt.x, pt.y))
                {
                    // Reflow can change the text at every source cell.
                    self.activate_pane(id)?;
                }
                self.pointer.clear_hover();
                self.window.set_cursor(CursorIcon::Text);
            }
        }
        Ok(None)
    }
}
