use super::multiplexer::{PaneId, PanePlacement, PaneRect};
use super::wheel::is_notched;
use super::{Host, is_window_drag_chord, open_web_link};
use crate::config::Direction;
use anyhow::{Context, Result};
use laztty_core::{Key, Modes, Modifiers, MouseButton, MouseEvent, MousePixels, SelectionKind};
use laztty_render::GridPlacement;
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
                if state == ElementState::Pressed {
                    self.wheel_animation = None;
                }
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
                let notched = is_notched(delta);
                if !notched {
                    // WebView hit testing may flush a pending paint first.
                    self.wheel_animation = None;
                }
                let hovered = self.pane_at_pixel(point).map(|(pane, _, _)| pane.id);
                if !self.dragging
                    && self.app_button.is_none()
                    && hovered.is_none()
                    && self.footer_tab_at(point).is_none()
                {
                    return Ok(());
                }
                if !self.dragging
                    && self.app_button.is_none()
                    && self.split_drag.is_none()
                    && self.webview_wheel(delta, point)?
                {
                    self.wheel_animation = None;
                    return Ok(());
                }
                if self.scroll_history_wheel(delta, point, hovered, notched) {
                    return Ok(());
                }
                self.wheel_animation = None;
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
        self.wheel_animation = None;
        self.split_drag = None;
        self.pressed_link = None;
        self.dragging = false;
        self.set_drag_scroll(0);
        self.app_button = None;
    }

    pub(super) fn pane_at_pointer(&self, point: POINT) -> Option<(PanePlacement, (u16, i32))> {
        let (pane, col, y) = self.pane_at_pixel(point)?;
        let row = shifted_row(y, self.renderer.cell_size().1, self.scroll_pixels(pane.id));
        Some((pane, (col, row)))
    }

    pub(super) fn pane_grid(&self, pane: PaneRect) -> GridPlacement {
        self.renderer
            .grid_placement()
            .at_cell((pane.x, pane.y), self.renderer.cell_size())
    }

    fn body_cell(&self, point: POINT) -> (i64, i64) {
        let (cw, ch) = self.renderer.cell_size();
        let (x, y) = self
            .renderer
            .grid_placement()
            .local_pixel((point.x, point.y));
        (x.div_euclid(i64::from(cw)), y.div_euclid(i64::from(ch)))
    }

    fn body_cell_at(&self, point: POINT) -> Option<(u16, u16)> {
        let (col, row) = self.body_cell(point);
        Some((col.try_into().ok()?, row.try_into().ok()?))
    }

    pub(super) fn pane_at_pixel(&self, point: POINT) -> Option<(PanePlacement, u16, i64)> {
        let (col, row) = self.body_cell_at(point)?;
        let pane = self
            .session
            .visible()
            .into_iter()
            .find(|pane| pane.rect.contains(col, row))?;
        let (_, y) = self.pane_grid(pane.rect).local_pixel((point.x, point.y));
        Some((pane, col - pane.rect.x, y))
    }

    pub(super) fn scroll_pixels(&self, pane: PaneId) -> u32 {
        if !self.scroll_phase_enabled(pane) {
            return 0;
        }
        let fraction = self
            .session
            .session(pane)
            .map_or(0., |session| session.scroll_fraction());
        fraction_pixels(fraction, self.renderer.cell_size().1)
    }

    pub(super) fn scroll_phase_enabled(&self, pane: PaneId) -> bool {
        self.config_error.is_none()
            && self.webview_error.is_none()
            && (pane != self.session.active_id()
                || (self.search.is_none()
                    && !self.copy_mode
                    && self.command_palette.is_none()
                    && !self.composing))
    }

    fn mouse_position(&self, point: POINT, pane: PaneRect) -> (u16, MousePixels) {
        let (cell_width, cell_height) = self.renderer.cell_size();
        let (x, y) = self.pane_grid(pane).local_pixel((point.x, point.y));
        let pixels = MousePixels {
            x: x.max(0) as u32,
            y: y.max(0) as u32,
            cell_width,
            cell_height,
        };
        let row = (pixels.y / cell_height).min(u32::from(pane.h.saturating_sub(1)));
        (row as u16, pixels)
    }

    fn scroll_history_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
        hovered: Option<PaneId>,
        notched: bool,
    ) -> bool {
        if self.split_drag.is_some() {
            return false;
        }
        let active = self.session.active_id();
        let target = if self.dragging || self.app_button.is_some() {
            Some(active)
        } else if self.footer_tab_at(point).is_some() {
            None
        } else {
            hovered
        };
        let Some(pane) = target else { return false };
        if !self.scroll_phase_enabled(pane) {
            return false;
        }
        let Some(session) = self.session.session(pane) else {
            return false;
        };
        if !history_wheel_allowed(session.modes(), self.modifiers, self.dragging) {
            return false;
        }

        let rows = history_wheel_rows(delta, self.renderer.cell_size().1);
        self.wheel_remainder = 0.;
        if rows == 0. {
            return true;
        }
        if notched && !self.dragging && self.app_button.is_none() {
            self.pressed_link = None;
            self.schedule_wheel(pane, rows);
            return true;
        }
        self.wheel_animation = None;
        if session.scroll_precise(rows) {
            self.scroll_pending = true;
            self.pressed_link = None;
            self.refresh_hover_position();
            if self.dragging {
                self.drag_point = point;
                self.extend_drag();
            }
            self.invalidate();
        }
        true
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
        let (col, row) = self.body_cell_at(point)?;
        self.session.visible().into_iter().find_map(|pane| {
            let direction = if u32::from(col) == pane.rect.right()
                && col < self.grid_cells.0
                && row >= pane.rect.y
                && u32::from(row) < pane.rect.bottom()
            {
                Direction::Right
            } else if u32::from(row) == pane.rect.bottom()
                && row < self.grid_cells.1
                && col >= pane.rect.x
                && u32::from(col) < pane.rect.right()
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
        let (col, row) = self.body_cell(point);
        let delta = match split.direction {
            Direction::Right => col - i64::from(pane.rect.right()),
            _ => row - i64::from(pane.rect.bottom()),
        };
        let delta = delta.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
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
        let Some((_, (col, _))) = self.pane_at_pointer(point) else {
            return Ok(());
        };
        let (row, mouse_pixels) = self.mouse_position(point, pane.rect);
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
                session.mouse_at(event, col, row, mods, mouse_pixels)?;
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
        if self.scroll_pending && matches!(input, PointerInput::Button(..)) {
            self.paint()?;
            if self.scroll_pending {
                return Ok(());
            }
        }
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
        if !self.dragging
            && self.app_button.is_none()
            && !matches!(input, PointerInput::Wheel(_))
            && self.webview_pointer(input, pt)?
        {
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
                            && session.link_target_at(local.0, local.1).is_some()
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
        let pane = self.pane_grid(rect);
        let pane_top = i64::from(pane.origin.1);
        let (_, pane_end) =
            pane.cell_pixel((0, i32::from(self.cells.1)), self.renderer.cell_size());
        let (col, row, right) = self.pointer_cell(pt);
        let (mouse_row, mouse_pixels) = self.mouse_position(pt, rect);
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
                    && self.session.link_target_at(col, row).is_some())
            {
                self.invalidate();
            }
        }
        if self.status_line_visible()
            && i64::from(pt.y) >= pane_end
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
                    palette.press(col, mouse_row, self.cells)
                }
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    let (dismiss, action) = palette.release(col, mouse_row, self.cells);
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
                    self.session
                        .mouse_at(event, col, mouse_row, mods, mouse_pixels)?;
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
                self.session.mouse_at(
                    MouseEvent::Press(button),
                    col,
                    mouse_row,
                    mods,
                    mouse_pixels,
                )?;
            }
            PointerInput::Button(ElementState::Released, button)
                if self.app_button == Some(button) =>
            {
                self.session.mouse_at(
                    MouseEvent::Release(button),
                    col,
                    mouse_row,
                    mods,
                    mouse_pixels,
                )?;
                self.app_button = None;
            }
            PointerInput::Move if report => self.session.mouse_at(
                MouseEvent::Move(self.app_button),
                col,
                mouse_row,
                mods,
                mouse_pixels,
            )?,
            PointerInput::Button(ElementState::Pressed, MouseButton::Left) if !mods.ctrl => {
                self.dragging = true;
                self.drag_point = pt;
                let single = if mods.shift && !modes.mouse_reporting {
                    self.session
                        .selection_shift_click_at(col, row, right, mods.alt);
                    true
                } else {
                    let kind = if mods.alt {
                        SelectionKind::Block
                    } else {
                        self.clicks.at(pt.x, pt.y)
                    };
                    self.session.selection_start_at(col, row, right, kind);
                    kind == SelectionKind::Simple
                };
                self.pressed_link =
                    if single && body_cell.is_some() && !mods.alt && !modes.mouse_reporting {
                        self.session.link_target_at(col, row)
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
                            && self.session.link_target_at(col, row).as_ref() == Some(target)
                    });
                    self.dragging = false;
                    self.set_drag_scroll(0);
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

pub(super) fn fraction_pixels(fraction: f64, cell_height: u32) -> u32 {
    (fraction * f64::from(cell_height))
        .round()
        .clamp(0., f64::from(cell_height.saturating_sub(1))) as u32
}

pub(super) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}

fn history_wheel_rows(delta: MouseScrollDelta, cell_height: u32) -> f64 {
    match delta {
        MouseScrollDelta::LineDelta(_, notches) => f64::from(notches) * 3.,
        MouseScrollDelta::PixelDelta(pixels) => pixels.y / f64::from(cell_height.max(1)),
    }
}

pub(super) fn history_wheel_allowed(modes: Modes, mods: Modifiers, dragging: bool) -> bool {
    let forward = !mods.shift && !dragging;
    !modes.alternate_screen && !(forward && (modes.mouse_reporting || (mods.ctrl && !mods.alt)))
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
    fn history_wheel_maps_physical_pixels_and_partial_notches() {
        let pixels = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., 7.));
        let fraction = history_wheel_rows(pixels, 20);
        assert_eq!(fraction_pixels(fraction, 20), 7);
        assert_eq!(shifted_row(0, 20, 7), -1);
        assert_eq!(shifted_row(6, 20, 7), -1);
        assert_eq!(shifted_row(7, 20, 7), 0);
        assert_eq!(shifted_row(27, 20, 7), 1);
        assert_eq!(
            history_wheel_rows(MouseScrollDelta::LineDelta(0., 1.), 20),
            3.
        );
        assert_eq!(
            history_wheel_rows(MouseScrollDelta::LineDelta(0., -0.25), 20),
            -0.75
        );
    }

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
