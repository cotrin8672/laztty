use super::multiplexer::{PaneId, PanePlacement};
use super::{Host, is_window_drag_chord, open_web_link};
use crate::config::Direction;
use anyhow::{Context, Result};
use laztty_core::{Key, Modifiers, MouseButton, MouseEvent, SelectionKind};
use windows_sys::Win32::Foundation::POINT;
use winit::event::{ElementState, MouseButton as WinitButton, MouseScrollDelta, WindowEvent};
use winit::window::CursorIcon;

#[derive(Clone, Copy)]
pub(super) enum PointerInput {
    Move,
    Button(ElementState, MouseButton),
    Wheel(i32),
}

#[derive(Clone, Copy)]
pub(super) struct SplitDrag {
    pane: PaneId,
    direction: Direction,
}

impl Host {
    pub(super) fn pointer_event(&mut self, event: WindowEvent) -> Result<()> {
        let input = match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                self.modifiers = Modifiers {
                    shift: state.shift_key(),
                    ctrl: state.control_key(),
                    alt: state.alt_key(),
                };
                self.super_pressed = state.super_key();
                return Ok(());
            }
            WindowEvent::CursorLeft { .. } => {
                self.webview_pointer_left();
                self.pointer_inside = false;
                self.hover_pane = None;
                self.hover_cell = None;
                if self.link_cursor {
                    self.invalidate();
                }
                return Ok(());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer_position = Some(POINT {
                    x: position.x.floor() as i32,
                    y: position.y.floor() as i32,
                });
                self.pointer_inside = true;
                PointerInput::Move
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    WinitButton::Left => MouseButton::Left,
                    WinitButton::Middle => MouseButton::Middle,
                    WinitButton::Right => MouseButton::Right,
                    _ => return Ok(()),
                };
                if state == ElementState::Pressed
                    && button == MouseButton::Left
                    && is_window_drag_chord(self.modifiers, self.super_pressed)
                    && self.window.is_resizable()
                    && self.window.fullscreen().is_none()
                {
                    self.restore_terminal_focus();
                    self.cancel_pointer();
                    self.window.drag_window().context("drag terminal window")?;
                    return Ok(());
                }
                PointerInput::Button(state, button)
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let Some(point) = self.pointer_position else {
                    return Ok(());
                };
                if !self.dragging
                    && self.app_button.is_none()
                    && self.pane_at_pointer(point).is_none()
                    && self.footer_tab_at(point).is_none()
                {
                    return Ok(());
                }
                let ticks = wheel_ticks(
                    &mut self.wheel_remainder,
                    delta,
                    self.renderer.cell_size().1,
                );
                if ticks == 0 {
                    return Ok(());
                }
                PointerInput::Wheel(ticks)
            }
            _ => return Ok(()),
        };
        self.pointer_input(input)
    }

    pub(super) fn cancel_pointer(&mut self) {
        self.split_drag = None;
        self.pressed_link = None;
        self.dragging = false;
        self.set_drag_scroll(0);
        self.app_button = None;
    }

    pub(super) fn pane_at_pointer(&self, point: POINT) -> Option<(PanePlacement, (u16, u16))> {
        let (cw, ch) = self.renderer.cell_size();
        let col = u16::try_from(u32::try_from(point.x).ok()? / cw).ok()?;
        let row = u16::try_from(
            u32::try_from(point.y)
                .ok()?
                .checked_sub(self.renderer.content_top())?
                / ch,
        )
        .ok()?;
        self.session.visible().into_iter().find_map(|pane| {
            (col >= pane.rect.x
                && col < pane.rect.x.saturating_add(pane.rect.w)
                && row >= pane.rect.y
                && row < pane.rect.y.saturating_add(pane.rect.h))
            .then(|| (pane, (col - pane.rect.x, row - pane.rect.y)))
        })
    }

    fn footer_tab_at(&self, point: POINT) -> Option<usize> {
        let (cw, ch) = self.renderer.cell_size();
        if !self.status_line_visible()
            || point.y < self.size.1.saturating_sub(ch) as i32
            || point.y >= self.size.1 as i32
            || point.x < 0
        {
            return None;
        }
        self.status_line.tab_at((point.x as u32 / cw) as u16)
    }

    fn split_at_pointer(&self, point: POINT) -> Option<SplitDrag> {
        let (cw, ch) = self.renderer.cell_size();
        let col = u16::try_from(u32::try_from(point.x).ok()? / cw).ok()?;
        let row = u16::try_from(
            u32::try_from(point.y)
                .ok()?
                .checked_sub(self.renderer.content_top())?
                / ch,
        )
        .ok()?;
        self.session.visible().into_iter().find_map(|pane| {
            let direction = if col == pane.rect.x + pane.rect.w
                && col < self.grid_cells.0
                && row >= pane.rect.y
                && row < pane.rect.y + pane.rect.h
            {
                Direction::Right
            } else if row == pane.rect.y + pane.rect.h
                && row < self.grid_cells.1
                && col >= pane.rect.x
                && col < pane.rect.x + pane.rect.w
            {
                Direction::Down
            } else {
                return None;
            };
            Some(SplitDrag {
                pane: pane.id,
                direction,
            })
        })
    }

    fn move_split(&mut self, point: POINT, split: SplitDrag) -> Result<()> {
        let Some(pane) = self
            .session
            .visible()
            .into_iter()
            .find(|pane| pane.id == split.pane)
        else {
            self.split_drag = None;
            return Ok(());
        };
        let (cw, ch) = self.renderer.cell_size();
        let delta = match split.direction {
            Direction::Right => {
                point.x.div_euclid(cw as i32) - i32::from(pane.rect.x + pane.rect.w)
            }
            _ => {
                (point.y - self.renderer.content_top() as i32).div_euclid(ch as i32)
                    - i32::from(pane.rect.y + pane.rect.h)
            }
        };
        let mut changed = self.session.adjust(split.pane, split.direction, delta);
        if !changed && delta != 0 {
            for _ in 0..delta
                .unsigned_abs()
                .min(u32::from(self.grid_cells.0.max(self.grid_cells.1)))
            {
                if !self
                    .session
                    .adjust(split.pane, split.direction, delta.signum())
                {
                    break;
                }
                changed = true;
            }
        }
        if changed {
            self.relayout_sessions()?;
        }
        Ok(())
    }

    fn inactive_wheel(&mut self, pane: PanePlacement, point: POINT, ticks: i32) -> Result<()> {
        let mods = self.modifiers;
        if mods.ctrl && !mods.alt && !mods.shift {
            return self.zoom_by(Some(ticks));
        }
        let Some((_, (col, row))) = self.pane_at_pointer(point) else {
            return Ok(());
        };
        let Some(session) = self.session.session(pane.id) else {
            return Ok(());
        };
        let modes = session.modes();
        if !mods.shift && modes.mouse_reporting {
            let event = if ticks > 0 {
                MouseEvent::WheelUp
            } else {
                MouseEvent::WheelDown
            };
            for _ in 0..ticks.unsigned_abs() {
                session.mouse(event, col, row, mods)?;
            }
        } else if !mods.shift && modes.alternate_screen && modes.alternate_scroll {
            let key = if ticks > 0 { Key::Up } else { Key::Down };
            for _ in 0..ticks.unsigned_abs() * 3 {
                session.key(key, Modifiers::default())?;
            }
        } else {
            session.scroll(ticks * 3);
        }
        self.invalidate();
        Ok(())
    }

    fn pointer_input(&mut self, input: PointerInput) -> Result<()> {
        // Winit buttons and wheel events use the last CursorMoved position.
        let Some(pt) = self.pointer_position else {
            return Ok(());
        };
        if let Some(split) = self.split_drag {
            match input {
                PointerInput::Move => self.move_split(pt, split)?,
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    self.split_drag = None
                }
                _ => (),
            }
            return Ok(());
        }
        if !self.dragging && self.app_button.is_none() && self.webview_pointer(input, pt)? {
            return Ok(());
        }
        if !self.dragging && self.app_button.is_none() {
            if let Some(tab) = self.footer_tab_at(pt) {
                if self.hover_cell.take().is_some() {
                    self.invalidate();
                }
                self.hover_pane = None;
                match input {
                    PointerInput::Button(ElementState::Pressed, MouseButton::Left) => {
                        self.activate_tab(tab)?
                    }
                    PointerInput::Wheel(ticks) => {
                        self.activate_tab(self.session.relative_tab(-ticks))?
                    }
                    PointerInput::Move => self.window.set_cursor(CursorIcon::Pointer),
                    _ => (),
                }
                return Ok(());
            }
            if let Some(split) = self.split_at_pointer(pt) {
                if self.hover_cell.take().is_some() {
                    self.invalidate();
                }
                self.hover_pane = None;
                self.window.set_cursor(match split.direction {
                    Direction::Right => CursorIcon::ColResize,
                    _ => CursorIcon::RowResize,
                });
                if matches!(
                    input,
                    PointerInput::Button(ElementState::Pressed, MouseButton::Left)
                ) {
                    self.cancel_pointer();
                    self.split_drag = Some(split);
                }
                return Ok(());
            }
            if let Some((pane, local)) = self.pane_at_pointer(pt) {
                if matches!(input, PointerInput::Button(ElementState::Pressed, _)) {
                    self.activate_pane(pane.id)?;
                } else if matches!(input, PointerInput::Wheel(_))
                    && pane.id != self.session.active_id()
                {
                    if let PointerInput::Wheel(ticks) = input {
                        self.inactive_wheel(pane, pt, ticks)?;
                    }
                    return Ok(());
                } else if matches!(input, PointerInput::Move) && pane.id != self.session.active_id()
                {
                    self.hover_pane = Some(pane.id);
                    self.hover_cell = Some(local);
                    let link = self.session.session(pane.id).is_some_and(|session| {
                        !session.modes().mouse_reporting
                            && session.link_target(local.0, local.1).is_some()
                    });
                    self.window.set_cursor(if link {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Text
                    });
                    self.invalidate();
                    return Ok(());
                }
            } else {
                self.hover_cell = None;
                self.hover_pane = None;
                self.window.set_cursor(CursorIcon::Text);
                return Ok(());
            }
        }
        let rect = self.session.active_rect();
        let pane_top =
            self.renderer.content_top() + u32::from(rect.y) * self.renderer.cell_size().1;
        let pane_end = pane_top + u32::from(self.cells.1) * self.renderer.cell_size().1;
        let (col, row, right) = self.pointer_cell(pt);
        let body_cell = self.cell_under_pointer(pt);
        if matches!(input, PointerInput::Move) && !self.link_cursor {
            self.window.set_cursor(CursorIcon::Text);
        }
        if matches!(input, PointerInput::Move)
            && (body_cell != self.hover_cell || self.hover_pane != Some(self.session.active_id()))
        {
            self.hover_cell = body_cell;
            self.hover_pane = body_cell.map(|_| self.session.active_id());
            if body_cell.is_none() && self.link_cursor && !self.dragging {
                self.window.set_cursor(CursorIcon::Text);
            }
            if self.link_cursor
                || (!self.dragging
                    && body_cell.is_some()
                    && self.command_palette.is_none()
                    && self.search.is_none()
                    && !self.session.modes().mouse_reporting
                    && self.session.link_target(col, row).is_some())
            {
                self.invalidate();
            }
        }
        if self.status_line_visible()
            && pt.y >= pane_end as i32
            && !self.dragging
            && self.app_button.is_none()
        {
            return Ok(());
        }
        if self.search.is_some() || self.copy_mode {
            if let PointerInput::Wheel(ticks) = input {
                self.session.scroll(ticks * 3);
            }
            return Ok(());
        }
        if let Some(palette) = &mut self.command_palette {
            match input {
                PointerInput::Wheel(ticks) => {
                    palette.move_by(-(ticks as isize));
                    self.invalidate();
                }
                PointerInput::Button(ElementState::Pressed, MouseButton::Left) => {
                    palette.press(col, row, self.cells)
                }
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    let (dismiss, action) = palette.release(col, row, self.cells);
                    if dismiss {
                        self.command_palette = None;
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
        let mods = self.modifiers;
        let modes = self.session.modes();
        let forward = !mods.shift && !self.dragging;
        let report = forward && modes.mouse_reporting;
        if let PointerInput::Wheel(ticks) = input {
            self.pressed_link = None;
            if forward && !mods.alt && mods.ctrl {
                self.zoom_by(Some(ticks))?;
            } else if report {
                let event = if ticks > 0 {
                    MouseEvent::WheelUp
                } else {
                    MouseEvent::WheelDown
                };
                for _ in 0..ticks.unsigned_abs() {
                    self.session.mouse(event, col, row, mods)?;
                }
            } else if forward && modes.alternate_screen && modes.alternate_scroll {
                let key = if ticks > 0 { Key::Up } else { Key::Down };
                for _ in 0..ticks.unsigned_abs() * 3 {
                    self.session.key(key, Modifiers::default())?;
                }
            } else {
                self.session.scroll(ticks * 3);
                if self.dragging {
                    self.drag_point = pt;
                    self.extend_drag();
                }
            }
            return Ok(());
        }
        match input {
            PointerInput::Button(
                ElementState::Pressed,
                MouseButton::Middle | MouseButton::Right,
            ) if !self.options.report_unmodified_auxiliary_buttons
                && !mods.alt
                && !mods.shift
                && !mods.ctrl => {}
            PointerInput::Button(ElementState::Pressed, button) if report => {
                self.app_button = Some(button);
                self.session
                    .mouse(MouseEvent::Press(button), col, row, mods)?;
            }
            PointerInput::Button(ElementState::Released, button)
                if self.app_button == Some(button) =>
            {
                self.session
                    .mouse(MouseEvent::Release(button), col, row, mods)?;
                self.app_button = None;
            }
            PointerInput::Move if report => {
                self.session
                    .mouse(MouseEvent::Move(self.app_button), col, row, mods)?
            }
            PointerInput::Button(ElementState::Pressed, MouseButton::Left) if !mods.ctrl => {
                self.dragging = true;
                self.drag_point = pt;
                let single = if mods.shift && !modes.mouse_reporting {
                    self.session
                        .selection_shift_click(col, row, right, mods.alt);
                    true
                } else {
                    let kind = if mods.alt {
                        SelectionKind::Block
                    } else {
                        self.clicks.at(pt.x, pt.y)
                    };
                    self.session.selection_start(col, row, right, kind);
                    kind == SelectionKind::Simple
                };
                self.pressed_link =
                    if single && body_cell.is_some() && !mods.alt && !modes.mouse_reporting {
                        self.session.link_target(col, row)
                    } else {
                        None
                    };
            }
            PointerInput::Move
            | PointerInput::Button(ElementState::Released, MouseButton::Left)
                if self.dragging =>
            {
                let moved = self.pointer_cell(self.drag_point) != (col, row, right);
                self.drag_point = pt;
                if moved {
                    self.pressed_link = None;
                    self.extend_drag();
                }
                if matches!(input, PointerInput::Button(ElementState::Released, _)) {
                    let copied = self.copy();
                    let open = self.pressed_link.take().filter(|target| {
                        !copied
                            && body_cell.is_some()
                            && !mods.alt
                            && !mods.ctrl
                            && !modes.mouse_reporting
                            && self.session.link_target(col, row).as_ref() == Some(target)
                    });
                    self.dragging = false;
                    self.set_drag_scroll(0);
                    if let Some(target) = open {
                        open_web_link(self.hwnd, &target);
                    }
                } else {
                    let ch = self.renderer.cell_size().1 as i32;
                    let height = pane_end as i32;
                    let amount = if pt.y < pane_top as i32 {
                        1 + (pane_top as i32 - pt.y - 1) / ch
                    } else if pt.y >= height {
                        -1 - (pt.y - height) / ch
                    } else {
                        0
                    };
                    self.set_drag_scroll(amount.clamp(-20, 20));
                }
            }
            _ => (),
        }
        Ok(())
    }
}

fn wheel_ticks(remainder: &mut f64, delta: MouseScrollDelta, cell_height: u32) -> i32 {
    *remainder += match delta {
        MouseScrollDelta::LineDelta(_, lines) => f64::from(lines),
        MouseScrollDelta::PixelDelta(pixels) => pixels.y / f64::from(cell_height.max(1)),
    };
    // LineDelta uses f32, and pixel-to-cell division also introduces rounding.
    // Snap complete lines at that precision while retaining fractional steps.
    let nearest = remainder.round();
    if nearest != 0.
        && (*remainder - nearest).abs() <= f64::from(f32::EPSILON) * remainder.abs().max(1.)
    {
        *remainder = nearest;
    }
    let ticks = remainder.trunc() as i32;
    *remainder -= f64::from(ticks);
    ticks
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    #[test]
    fn fractional_lines_and_physical_pixels_keep_their_remainder() {
        let mut remainder = 0.;
        assert_eq!(
            wheel_ticks(&mut remainder, MouseScrollDelta::LineDelta(0., 0.5), 20),
            0
        );
        assert_eq!(
            wheel_ticks(&mut remainder, MouseScrollDelta::LineDelta(0., 0.5), 20),
            1
        );
        assert_eq!(
            wheel_ticks(
                &mut remainder,
                MouseScrollDelta::LineDelta(0., 19. / 120.),
                20
            ),
            0
        );
        assert_eq!(
            wheel_ticks(
                &mut remainder,
                MouseScrollDelta::LineDelta(0., 101. / 120.),
                20
            ),
            1
        );
        let pixel = |y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., y));
        assert_eq!(wheel_ticks(&mut remainder, pixel(-7.), 20), 0);
        assert_eq!(wheel_ticks(&mut remainder, pixel(-14.), 20), -1);
        assert!((remainder + 0.05).abs() < 1e-12);
        assert_eq!(wheel_ticks(&mut remainder, pixel(-19.), 20), -1);
        assert!(remainder.abs() < 1e-12);
    }
}
