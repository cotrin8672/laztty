mod routing;

use super::PointerInput;
use crate::chrome::ChromeHit;
use crate::host::{
    Host, dividers,
    pointer_capture::{AppButton, DragScrollTransition},
    win32::open_web_link,
};
use anyhow::Result;
use laztty_core::{MouseButton, MouseEvent, SelectionKind};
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

    fn handle_terminal_pointer(
        &mut self,
        input: PointerInput,
        pt: POINT,
        known_body_cell: Option<(u16, i32)>,
    ) -> Result<()> {
        let rect = self.session.active_rect();
        let pane = self.pane_grid(self.session.active_id(), rect);
        let pane_top = i64::from(pane.origin.1);
        let (_, pane_end) =
            pane.cell_pixel((0, i32::from(self.cells.1)), self.renderer.cell_size());
        let (col, row, right) = self.pointer_cell(pt);
        let (mouse_row, mouse_pixels) = self.mouse_position(pt, self.session.active_id(), rect);
        let body_cell = known_body_cell.or_else(|| self.active_pane_cell_at(rect, pt));
        if matches!(input, PointerInput::Move) && !self.pointer.link_cursor() {
            self.window.set_cursor(CursorIcon::Text);
        }
        if matches!(input, PointerInput::Move)
            && (body_cell != self.pointer.hover_cell()
                || self.pointer.hover_pane() != Some(self.session.active_id()))
        {
            self.pointer
                .set_hover(body_cell.map(|_| self.session.active_id()), body_cell);
            if body_cell.is_none() && self.pointer.link_cursor() && !self.pointer.is_dragging() {
                self.window.set_cursor(CursorIcon::Text);
            }
            if self.pointer.link_cursor()
                || (!self.pointer.is_dragging()
                    && body_cell.is_some()
                    && !self.overlay.blocks_scroll_phase()
                    && !self.session.modes().mouse_reporting
                    && self.session.link_target_at(col, row).is_some())
            {
                self.invalidate();
            }
        }
        if self.overlay.scrolls_on_wheel() {
            if let PointerInput::Wheel(ticks) = input {
                self.session.scroll(ticks * 3);
            }
            return Ok(());
        }
        if let Some(palette) = self.overlay.palette_mut() {
            match input {
                PointerInput::Wheel(ticks) => {
                    palette.move_by(-(ticks as isize));
                    self.invalidate();
                }
                PointerInput::Button(ElementState::Pressed, MouseButton::Left) => {
                    palette.press(col, mouse_row, self.cells)
                }
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    let (dismiss, action) = palette.release(col, mouse_row, self.cells);
                    if dismiss {
                        self.overlay.close_palette();
                    }
                    if let Some(action) = action {
                        self.perform(action)?;
                    }
                    self.invalidate();
                }
                _ => (),
            }
            return Ok(());
        }
        if let PointerInput::Wheel(ticks) = input {
            self.pointer.clear_pressed_link();
            return self.terminal_wheel(
                self.session.active_id(),
                pt,
                (col, mouse_row, mouse_pixels),
                ticks,
            );
        }
        // A pane offering drags hears of the gesture alongside ordinary mouse input.
        match input {
            PointerInput::Button(ElementState::Pressed, MouseButton::Left) => {
                self.dnd_gesture(Some(true), pt)?
            }
            PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                self.dnd_gesture(Some(false), pt)?
            }
            PointerInput::Move => self.dnd_gesture(None, pt)?,
            _ => (),
        }
        let mods = self.modifiers;
        let modes = self.session.modes();
        let report = !mods.shift && !self.pointer.is_dragging() && modes.mouse_reporting;
        match input {
            PointerInput::Button(
                ElementState::Pressed,
                button @ (MouseButton::Middle | MouseButton::Right),
            ) if !mods.shift
                && !crate::window_state::report_mouse_press(
                    true,
                    self.options.report_unmodified_auxiliary_buttons,
                    mods,
                    button,
                ) => {}
            PointerInput::Button(ElementState::Pressed, button)
                if crate::window_state::report_mouse_press(
                    report,
                    self.options.report_unmodified_auxiliary_buttons,
                    mods,
                    button,
                ) =>
            {
                self.pointer.press_app_button(AppButton {
                    pane: self.session.active_id(),
                    button,
                    col,
                    row: mouse_row,
                    mods,
                    pixels: mouse_pixels,
                });
                self.session.mouse_at(
                    MouseEvent::Press(button),
                    col,
                    mouse_row,
                    mods,
                    mouse_pixels,
                )?;
            }
            PointerInput::Button(ElementState::Released, button)
                if self.pointer.matches_app_button(button) =>
            {
                self.session.mouse_at(
                    MouseEvent::Release(button),
                    col,
                    mouse_row,
                    mods,
                    mouse_pixels,
                )?;
                self.pointer.take_app_button();
            }
            PointerInput::Move if report => {
                self.pointer
                    .update_app_button_position(col, mouse_row, mouse_pixels);
                self.session.mouse_at(
                    MouseEvent::Move(self.pointer.held_app_button()),
                    col,
                    mouse_row,
                    mods,
                    mouse_pixels,
                )?
            }
            PointerInput::Button(ElementState::Pressed, MouseButton::Left)
                if mods.ctrl && mods.alt && !mods.shift && !modes.mouse_reporting =>
            {
                if let Some((col, row)) = body_cell
                    && let Some(text) = self.session.command_output_at(col, row)
                {
                    crate::clipboard::set(self.notifications.clipboard_hwnd(self.hwnd), &text);
                }
            }
            PointerInput::Button(ElementState::Pressed, MouseButton::Left) if !mods.ctrl => {
                self.pointer.start_selection_drag(pt);
                let single = if mods.shift && !modes.mouse_reporting {
                    self.session
                        .selection_shift_click_at(col, row, right, mods.alt);
                    true
                } else {
                    let kind = if mods.alt {
                        SelectionKind::Block
                    } else {
                        self.pointer.click_selection_kind(pt.x, pt.y)
                    };
                    self.session.selection_start_at(col, row, right, kind);
                    kind == SelectionKind::Simple
                };
                self.pointer.set_pressed_link(
                    if single && body_cell.is_some() && !mods.alt && !modes.mouse_reporting {
                        self.session.link_target_at(col, row)
                    } else {
                        None
                    },
                );
            }
            PointerInput::Move
            | PointerInput::Button(ElementState::Released, MouseButton::Left)
                if self.pointer.is_dragging() =>
            {
                let moved = self.pointer_cell(self.pointer.drag_point()) != (col, row, right);
                self.pointer.set_drag_point(pt);
                if moved {
                    self.pointer.clear_pressed_link();
                    self.extend_drag();
                }
                if matches!(input, PointerInput::Button(ElementState::Released, _)) {
                    let copied = self.copy();
                    let open = self.pointer.take_pressed_link().filter(|target| {
                        !copied
                            && body_cell.is_some()
                            && !mods.alt
                            && !mods.ctrl
                            && !modes.mouse_reporting
                            && self.session.link_target_at(col, row).as_ref() == Some(target)
                    });
                    if self.pointer.finish_selection_drag() == DragScrollTransition::Stopped {
                        self.timers.clear_drag();
                    }
                    if let Some(target) = open {
                        open_web_link(self.hwnd, &target);
                    }
                } else {
                    let ch = i64::from(self.renderer.cell_size().1);
                    let y = i64::from(pt.y);
                    let amount = if y < pane_top {
                        1 + (pane_top - y - 1) / ch
                    } else if y >= pane_end {
                        -1 - (y - pane_end) / ch
                    } else {
                        0
                    };
                    self.set_drag_scroll(amount.clamp(-20, 20) as i32);
                }
            }
            _ => (),
        }
        Ok(())
    }
}
