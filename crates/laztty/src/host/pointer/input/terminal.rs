use super::PointerInput;
use crate::{
    config::Action,
    host::{
        Host,
        modal_overlay::ModalOverlay,
        pointer_capture::{AppButton, DragScrollTransition, PointerCapture},
        win32::open_web_link,
    },
    window_state::report_mouse_press,
};
use anyhow::Result;
use laztty_core::{Modes, Modifiers, MouseButton, MouseEvent, MousePixels, SelectionKind};
use laztty_session::PaneId;
use windows_sys::Win32::Foundation::POINT;
use winit::{
    event::ElementState::{Pressed, Released},
    window::CursorIcon,
};

impl Host {
    pub(super) fn handle_terminal_pointer(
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

        if matches!(input, PointerInput::Move) {
            self.update_terminal_hover(body_cell, col, row);
        }
        let mouse = (col, mouse_row, mouse_pixels);
        match foreground(
            &mut self.overlay,
            &mut self.pointer,
            input,
            (col, mouse_row),
            self.cells,
        ) {
            Foreground::Consumed => return Ok(()),
            Foreground::Scroll(lines) => {
                self.session.scroll(lines);
                return Ok(());
            }
            Foreground::Palette(action) => {
                if let Some(action) = action {
                    self.perform(action)?;
                }
                self.invalidate();
                return Ok(());
            }
            Foreground::Wheel(ticks) => {
                return self.terminal_wheel(self.session.active_id(), pt, mouse, ticks);
            }
            Foreground::Mouse => (),
        }
        // A pane offering drags hears of the gesture alongside ordinary mouse input.
        match input {
            PointerInput::Button(Pressed, MouseButton::Left) => self.dnd_gesture(Some(true), pt)?,
            PointerInput::Button(Released, MouseButton::Left) => {
                self.dnd_gesture(Some(false), pt)?
            }
            PointerInput::Move => self.dnd_gesture(None, pt)?,
            _ => (),
        }

        let policy = MousePolicy {
            mods: self.modifiers,
            modes: self.session.modes(),
            report_aux: self.options.report_unmodified_auxiliary_buttons,
        };
        let local = policy.dispatch(
            input,
            &mut self.pointer,
            mouse,
            || self.session.active_id(),
            |event| {
                self.session
                    .mouse_at(event, col, mouse_row, policy.mods, mouse_pixels)
            },
        )?;
        match local {
            Local::None => (),
            Local::CopyOutput => {
                if let Some((col, row)) = body_cell
                    && let Some(text) = self.session.command_output_at(col, row)
                {
                    crate::clipboard::set(self.notifications.clipboard_hwnd(self.hwnd), &text);
                }
            }
            Local::StartSelection => {
                self.begin_pointer_selection(pt, (col, row, right), body_cell.is_some(), policy)
            }
            Local::Drag { release } => self.update_pointer_selection(
                pt,
                (col, row, right),
                body_cell.is_some(),
                (pane_top, pane_end),
                policy,
                release,
            ),
        }
        Ok(())
    }

    fn update_pointer_selection(
        &mut self,
        pt: POINT,
        (col, row, right): (u16, i32, bool),
        in_body: bool,
        (pane_top, pane_end): (i64, i64),
        policy: MousePolicy,
        release: bool,
    ) {
        let moved = self.pointer_cell(self.pointer.drag_point()) != (col, row, right);
        self.pointer.set_drag_point(pt);
        if moved {
            self.pointer.clear_pressed_link();
            self.extend_drag();
        }

        if release {
            let copied = self.copy();
            let (scroll, open) = policy.end_selection(&mut self.pointer, copied, in_body, || {
                self.session.link_target_at(col, row)
            });
            if scroll == DragScrollTransition::Stopped {
                self.timers.clear_drag();
            }
            if let Some(target) = open {
                open_web_link(self.hwnd, &target);
            }
        } else {
            let ch = i64::from(self.renderer.cell_size().1);
            self.set_drag_scroll(drag_scroll(i64::from(pt.y), pane_top, pane_end, ch));
        }
    }

    fn update_terminal_hover(&mut self, body_cell: Option<(u16, i32)>, col: u16, row: i32) {
        if !self.pointer.link_cursor() {
            self.window.set_cursor(CursorIcon::Text);
        }
        if body_cell != self.pointer.hover_cell()
            || self.pointer.hover_pane() != Some(self.session.active_id())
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
    }

    fn begin_pointer_selection(
        &mut self,
        pt: POINT,
        (col, row, right): (u16, i32, bool),
        in_body: bool,
        policy: MousePolicy,
    ) {
        let MousePolicy { mods, modes, .. } = policy;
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
            if single && in_body && !mods.alt && !modes.mouse_reporting {
                self.session.link_target_at(col, row)
            } else {
                None
            },
        );
    }
}

enum Foreground {
    Consumed,
    Scroll(i32),
    Palette(Option<Action>),
    Wheel(i32),
    Mouse,
}

fn foreground(
    overlay: &mut ModalOverlay,
    pointer: &mut PointerCapture,
    input: PointerInput,
    (col, row): (u16, u16),
    cells: (u16, u16),
) -> Foreground {
    if overlay.scrolls_on_wheel() {
        return match input {
            PointerInput::Wheel(ticks) => Foreground::Scroll(ticks * 3),
            _ => Foreground::Consumed,
        };
    }
    if let Some(palette) = overlay.palette_mut() {
        return match input {
            PointerInput::Wheel(ticks) => {
                palette.move_by(-(ticks as isize));
                Foreground::Palette(None)
            }
            PointerInput::Button(Pressed, MouseButton::Left) => {
                palette.press(col, row, cells);
                Foreground::Consumed
            }
            PointerInput::Button(Released, MouseButton::Left) => {
                let (dismiss, action) = palette.release(col, row, cells);
                if dismiss {
                    overlay.close_palette();
                }
                Foreground::Palette(action)
            }
            _ => Foreground::Consumed,
        };
    }
    if let PointerInput::Wheel(ticks) = input {
        pointer.clear_pressed_link();
        return Foreground::Wheel(ticks);
    }
    Foreground::Mouse
}

#[derive(Clone, Copy)]
struct MousePolicy {
    mods: Modifiers,
    modes: Modes,
    report_aux: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Local {
    None,
    CopyOutput,
    StartSelection,
    Drag { release: bool },
}

impl MousePolicy {
    // Press and motion update the captured position before sending. A failed
    // release must leave the button held so the application can still receive it.
    fn dispatch(
        self,
        input: PointerInput,
        pointer: &mut PointerCapture,
        (col, row, pixels): (u16, u16, MousePixels),
        active: impl FnOnce() -> PaneId,
        send: impl FnOnce(MouseEvent) -> Result<()>,
    ) -> Result<Local> {
        let Self {
            mods,
            modes,
            report_aux,
        } = self;
        let report = !mods.shift && !pointer.is_dragging() && modes.mouse_reporting;
        match input {
            PointerInput::Button(Pressed, button @ (MouseButton::Middle | MouseButton::Right))
                if !mods.shift && !report_mouse_press(true, report_aux, mods, button) => {}
            PointerInput::Button(Pressed, button)
                if report_mouse_press(report, report_aux, mods, button) =>
            {
                pointer.press_app_button(AppButton {
                    pane: active(),
                    button,
                    col,
                    row,
                    mods,
                    pixels,
                });
                send(MouseEvent::Press(button))?;
            }
            PointerInput::Button(Released, button) if pointer.matches_app_button(button) => {
                send(MouseEvent::Release(button))?;
                pointer.take_app_button();
            }
            PointerInput::Move if report => {
                pointer.update_app_button_position(col, row, pixels);
                send(MouseEvent::Move(pointer.held_app_button()))?;
            }
            PointerInput::Button(Pressed, MouseButton::Left)
                if mods.ctrl && mods.alt && !mods.shift && !modes.mouse_reporting =>
            {
                return Ok(Local::CopyOutput);
            }
            PointerInput::Button(Pressed, MouseButton::Left) if !mods.ctrl => {
                return Ok(Local::StartSelection);
            }
            PointerInput::Move | PointerInput::Button(Released, MouseButton::Left)
                if pointer.is_dragging() =>
            {
                return Ok(Local::Drag {
                    release: matches!(input, PointerInput::Button(..)),
                });
            }
            _ => (),
        }
        Ok(Local::None)
    }

    fn end_selection(
        self,
        pointer: &mut PointerCapture,
        copied: bool,
        in_body: bool,
        link: impl FnOnce() -> Option<String>,
    ) -> (DragScrollTransition, Option<String>) {
        let open = pointer.take_pressed_link().filter(|target| {
            !copied
                && in_body
                && !self.mods.alt
                && !self.mods.ctrl
                && !self.modes.mouse_reporting
                && link().as_ref() == Some(target)
        });
        (pointer.finish_selection_drag(), open)
    }
}

fn drag_scroll(y: i64, pane_top: i64, pane_end: i64, ch: i64) -> i32 {
    let amount = if y < pane_top {
        1 + (pane_top - y - 1) / ch
    } else if y >= pane_end {
        -1 - (y - pane_end) / ch
    } else {
        0
    };
    amount.clamp(-20, 20) as i32
}

#[cfg(test)]
mod tests;
