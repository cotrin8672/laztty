use super::dividers::{self, SplitDrag};
use super::split_motion::PanePixels;
use super::{Host, is_window_drag_chord, open_web_link};
use crate::{chrome::ChromeHit, wheel_curve::is_notched};
use anyhow::{Context, Result};
use laztty_core::{Key, Modes, Modifiers, MouseButton, MouseEvent, MousePixels, SelectionKind};
use laztty_render::GridPlacement;
use laztty_session::Direction;
use laztty_session::{PaneId, PanePlacement, PaneRect};
use windows_sys::Win32::Foundation::POINT;
use winit::window::CursorIcon;
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton as WinitButton, MouseScrollDelta, WindowEvent},
};

#[derive(Clone, Copy)]
pub(super) enum PointerInput {
    Move,
    Button(ElementState, MouseButton),
    Wheel(i32),
}

/// A button reported to the application, with the pane that received the
/// press and the last position reported to it.
#[derive(Clone, Copy)]
pub(super) struct AppButton {
    pane: PaneId,
    button: MouseButton,
    col: u16,
    row: u16,
    mods: Modifiers,
    pixels: MousePixels,
}

pub(crate) fn client_point(position: PhysicalPosition<f64>) -> POINT {
    POINT {
        x: position.x.floor() as i32,
        y: position.y.floor() as i32,
    }
}

pub(crate) fn terminal_button(button: WinitButton) -> Option<MouseButton> {
    Some(match button {
        WinitButton::Left => MouseButton::Left,
        WinitButton::Middle => MouseButton::Middle,
        WinitButton::Right => MouseButton::Right,
        _ => return None,
    })
}

pub(crate) fn mouse_pixels(
    (x, y): (i64, i64),
    (cell_width, cell_height): (u32, u32),
) -> MousePixels {
    MousePixels {
        x: x.max(0) as u32,
        y: y.max(0) as u32,
        cell_width,
        cell_height,
    }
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
                self.chrome_pointer(None);
                if let Some(session) = self.hover_pane.and_then(|pane| self.session.session(pane)) {
                    session.clear_displayed_pointer();
                }
                self.hover_pane = None;
                self.hover_cell = None;
                if self.link_cursor {
                    self.invalidate();
                }
                return Ok(());
            }
            WindowEvent::CursorMoved { position, .. } => {
                let point = client_point(position);
                self.pointer_position = Some(point);
                self.pointer_inside = true;
                self.chrome_pointer(Some(point));
                PointerInput::Move
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed {
                    self.cancel_wheel_animation();
                }
                let Some(button) = terminal_button(button) else {
                    return Ok(());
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
                if !self.dragging
                    && self.app_button.is_none()
                    && self.split_drag.is_none()
                    && !self.chrome.covers(point)
                    && self.webview_wheel(delta, point)?
                {
                    self.wheel_animation = None;
                    return Ok(());
                }
                let hovered = self.pane_at_pixel(point).map(|(pane, _, _)| pane.id);
                if !self.dragging
                    && self.app_button.is_none()
                    && hovered.is_none()
                    && self.chrome.tab_at(point).is_none()
                {
                    return Ok(());
                }
                if self.scroll_history_wheel(delta, point, hovered, notched) {
                    return Ok(());
                }
                self.wheel_animation = None;
                let rows = wheel_rows(delta, self.renderer.cell_size().1, false);
                let ticks = wheel_ticks(&mut self.wheel_remainder, rows);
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
        if self.chrome.cancel_press(std::time::Instant::now()) {
            self.invalidate();
        }
        self.cancel_wheel_animation();
        self.split_drag = None;
        self.sidebar_drag = None;
        self.pressed_link = None;
        self.dragging = false;
        self.set_drag_scroll(0);
        self.app_button = None;
        self.cancel_dnd_gesture();
    }

    /// Before another pane becomes active, end an application drag in the
    /// pane that received its press. The next active pane receives no release.
    pub(super) fn release_app_button(&mut self) {
        if let Some(held) = self.app_button.take()
            && let Some(session) = self.session.session(held.pane)
        {
            let _ = session.mouse_at(
                MouseEvent::Release(held.button),
                held.col,
                held.row,
                held.mods,
                held.pixels,
            );
        }
    }

    pub(super) fn pane_at_pointer(&self, point: POINT) -> Option<(PanePlacement, (u16, i32))> {
        let (pane, col, y) = self.pane_at_pixel(point)?;
        let row = shifted_row(y, self.renderer.cell_size().1, self.scroll_pixels(pane.id));
        Some((pane, (col, row)))
    }

    pub(super) fn pane_grid(&self, id: PaneId, pane: PaneRect) -> GridPlacement {
        let body = self.renderer.grid_placement();
        if let Some(pixels) = self
            .presented_split
            .as_ref()
            .and_then(|split| split.pane(id))
        {
            GridPlacement {
                origin: pixels.origin,
                ..body
            }
        } else {
            body.at_cell((pane.x, pane.y), self.renderer.cell_size())
        }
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
        if self.chrome.covers(point) {
            return None;
        }
        self.session.visible().into_iter().find_map(|pane| {
            let (col, y) = self.pane_pixel_at(pane, point)?;
            Some((pane, col, y))
        })
    }

    fn pane_pixel_at(&self, pane: PanePlacement, point: POINT) -> Option<(u16, i64)> {
        let cell = self.renderer.cell_size();
        let body = self.body_grid((self.size.0, self.size.1));
        let pixels = PanePixels::live_terminal(self.presented_split.as_ref(), pane, body, cell)?;
        let point = (point.x, point.y);
        if !pixels.contains(point) {
            return None;
        }
        let grid = GridPlacement {
            origin: pixels.origin,
            ..body
        };
        let (x, y) = grid.local_pixel(point);
        let col = u16::try_from(x / i64::from(cell.0)).ok()?;
        Some((col, y))
    }

    fn active_pane_cell_at(&self, rect: PaneRect, point: POINT) -> Option<(u16, i32)> {
        if self.chrome.covers(point) {
            return None;
        }
        let pane = PanePlacement {
            id: self.session.active_id(),
            rect,
        };
        let (col, y) = self.pane_pixel_at(pane, point)?;
        let row = shifted_row(y, self.renderer.cell_size().1, self.scroll_pixels(pane.id));
        Some((col, row))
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
                    && self.command_palette.is_none()
                    && !self.keyboard.composing))
    }

    fn mouse_position(&self, point: POINT, id: PaneId, pane: PaneRect) -> (u16, MousePixels) {
        let point = self.pane_grid(id, pane).local_pixel((point.x, point.y));
        let pixels = mouse_pixels(point, self.renderer.cell_size());
        let row = (pixels.y / pixels.cell_height).min(u32::from(pane.h.saturating_sub(1)));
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
        } else if self.chrome.tab_at(point).is_some() {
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
        if !self.history_scroll_allowed(pane, session.modes()) {
            return false;
        }

        let rows = wheel_rows(delta, self.renderer.cell_size().1, true);
        self.wheel_remainder = 0.;
        if rows == 0. {
            return true;
        }
        if notched && self.animations_enabled && !self.dragging && self.app_button.is_none() {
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

    fn split_at_pointer(&self, point: POINT) -> Option<SplitDrag> {
        if self.chrome.covers(point)
            || self
                .presented_split
                .as_ref()
                .is_some_and(|frame| frame.contains((point.x, point.y)))
        {
            return None;
        }
        let cell = self.body_cell_at(point)?;
        dividers::split_at_cell(&self.session.visible(), self.grid_cells, cell)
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
        let delta = dividers::split_delta(split, pane.rect, self.body_cell(point));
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

    fn terminal_wheel(
        &mut self,
        pane: PaneId,
        point: POINT,
        (col, row, pixels): (u16, u16, MousePixels),
        ticks: i32,
    ) -> Result<()> {
        let mods = self.modifiers;
        let Some(session) = self.session.session(pane) else {
            return Ok(());
        };
        match wheel_mode(session.modes(), mods, self.dragging) {
            WheelMode::Zoom => return self.zoom_by(Some(ticks)),
            WheelMode::Mouse => {
                let event = wheel_event(ticks);
                for _ in 0..ticks.unsigned_abs() {
                    session.mouse_at(event, col, row, mods, pixels)?;
                }
            }
            WheelMode::Alternate => {
                let key = wheel_key(ticks);
                for _ in 0..ticks.unsigned_abs() * 3 {
                    session.key(key, Modifiers::default())?;
                }
            }
            WheelMode::History => {
                session.scroll(ticks * 3);
                if self.dragging {
                    self.drag_point = point;
                    self.extend_drag();
                }
            }
        }
        if pane != self.session.active_id() {
            self.invalidate();
        }
        Ok(())
    }

    fn pointer_input(&mut self, input: PointerInput) -> Result<()> {
        // Winit buttons and wheel events use the last CursorMoved position.
        let Some(pt) = self.pointer_position else {
            return Ok(());
        };
        if self.scroll_pending
            && self.split_transition.is_none()
            && matches!(input, PointerInput::Button(..))
        {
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
        if let Some(grab) = self.sidebar_drag {
            self.window.set_cursor(CursorIcon::ColResize);
            match input {
                PointerInput::Move => {
                    if dividers::drag_sidebar(&mut self.renderer, self.size.0, pt.x, grab) {
                        self.relayout_sessions()?;
                        self.invalidate();
                    }
                }
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    self.sidebar_drag = None
                }
                _ => (),
            }
            return Ok(());
        }
        if !self.dragging
            && self.app_button.is_none()
            && !matches!(input, PointerInput::Wheel(_))
            && !self.chrome.covers(pt)
            && let Some(grab) =
                dividers::sidebar_grab_at(&self.renderer, self.size.0, self.size.2, pt.x)
        {
            self.webview_pointer_left();
            if self.hover_cell.take().is_some() {
                self.invalidate();
            }
            self.hover_pane = None;
            self.window.set_cursor(CursorIcon::ColResize);
            if matches!(
                input,
                PointerInput::Button(ElementState::Pressed, MouseButton::Left)
            ) {
                self.cancel_pointer();
                self.sidebar_drag = Some(grab);
            }
            return Ok(());
        }
        if matches!(
            input,
            PointerInput::Button(ElementState::Released, MouseButton::Left)
        ) && let Some(button) = self
            .chrome
            .release(self.pointer_inside.then_some(pt), std::time::Instant::now())
        {
            if let Some(button) = button {
                self.taskbar_order_pending = true;
                crate::chrome::press_window_button(&self.window, self.hwnd, button);
            }
            self.invalidate();
            return Ok(());
        }
        let chrome = (!self.dragging && self.app_button.is_none())
            .then(|| self.chrome.hit(pt))
            .flatten();
        let covered = !self.dragging && self.app_button.is_none() && self.chrome.covers(pt);
        if !self.dragging
            && self.app_button.is_none()
            && chrome.is_none()
            && (!covered || self.webview_capture.is_some())
            && !matches!(input, PointerInput::Wheel(_))
            && self.webview_pointer(input, pt)?
        {
            return Ok(());
        }
        let mut known_body_cell = None;
        if !self.dragging && self.app_button.is_none() {
            if let Some(hit) = chrome {
                self.webview_pointer_left();
                if self.hover_cell.take().is_some() {
                    self.invalidate();
                }
                self.hover_pane = None;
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
                    (ChromeHit::Tab(_), PointerInput::Move) => {
                        self.window.set_cursor(CursorIcon::Pointer)
                    }
                    (ChromeHit::Button(_), PointerInput::Move) => {
                        self.window.set_cursor(CursorIcon::Default)
                    }
                    _ => (),
                }
                return Ok(());
            }
            if covered {
                self.webview_pointer_left();
                if self.hover_cell.take().is_some() {
                    self.invalidate();
                }
                self.hover_pane = None;
                self.window.set_cursor(CursorIcon::Default);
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
                        let (row, pixels) = self.mouse_position(pt, pane.id, pane.rect);
                        self.terminal_wheel(pane.id, pt, (local.0, row, pixels), ticks)?;
                    }
                    return Ok(());
                } else if matches!(input, PointerInput::Move) && pane.id != self.session.active_id()
                {
                    let hovered_changed =
                        self.hover_pane != Some(pane.id) || self.hover_cell != Some(local);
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
                    if hovered_changed {
                        self.invalidate();
                    }
                    return Ok(());
                } else if pane.id == self.session.active_id() {
                    known_body_cell = Some(local);
                }
            } else {
                if matches!(input, PointerInput::Button(ElementState::Pressed, _))
                    && let Some(split) = self.presented_split.as_ref()
                    && let Some(id) = split.retained_source_at((pt.x, pt.y))
                {
                    // Reflow can change the text at every source cell.
                    self.activate_pane(id)?;
                }
                self.hover_cell = None;
                self.hover_pane = None;
                self.window.set_cursor(CursorIcon::Text);
                return Ok(());
            }
        }
        let rect = self.session.active_rect();
        let pane = self.pane_grid(self.session.active_id(), rect);
        let pane_top = i64::from(pane.origin.1);
        let (_, pane_end) =
            pane.cell_pixel((0, i32::from(self.cells.1)), self.renderer.cell_size());
        let (col, row, right) = self.pointer_cell(pt);
        let (mouse_row, mouse_pixels) = self.mouse_position(pt, self.session.active_id(), rect);
        let body_cell = known_body_cell.or_else(|| self.active_pane_cell_at(rect, pt));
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
        if let PointerInput::Wheel(ticks) = input {
            self.pressed_link = None;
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
        let report = !mods.shift && !self.dragging && modes.mouse_reporting;
        match input {
            PointerInput::Button(
                ElementState::Pressed,
                MouseButton::Middle | MouseButton::Right,
            ) if !self.options.report_unmodified_auxiliary_buttons
                && !mods.alt
                && !mods.shift
                && !mods.ctrl => {}
            PointerInput::Button(ElementState::Pressed, button) if report => {
                self.app_button = Some(AppButton {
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
                if self.app_button.is_some_and(|held| held.button == button) =>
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
            PointerInput::Move if report => {
                if let Some(held) = &mut self.app_button {
                    (held.col, held.row, held.pixels) = (col, mouse_row, mouse_pixels);
                }
                self.session.mouse_at(
                    MouseEvent::Move(self.app_button.map(|held| held.button)),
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

pub(crate) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WheelMode {
    Zoom,
    Mouse,
    Alternate,
    History,
}

pub(crate) fn wheel_mode(modes: Modes, mods: Modifiers, dragging: bool) -> WheelMode {
    if mods.shift || dragging {
        WheelMode::History
    } else if mods.ctrl && !mods.alt {
        WheelMode::Zoom
    } else if modes.mouse_reporting {
        WheelMode::Mouse
    } else if modes.alternate_screen && modes.alternate_scroll {
        WheelMode::Alternate
    } else {
        WheelMode::History
    }
}

pub(crate) fn wheel_event(ticks: i32) -> MouseEvent {
    if ticks > 0 {
        MouseEvent::WheelUp
    } else {
        MouseEvent::WheelDown
    }
}

pub(crate) fn wheel_key(ticks: i32) -> Key {
    if ticks > 0 { Key::Up } else { Key::Down }
}

pub(crate) fn wheel_rows(delta: MouseScrollDelta, cell_height: u32, history: bool) -> f64 {
    match delta {
        MouseScrollDelta::LineDelta(_, notches) => {
            f64::from(notches) * if history { 3. } else { 1. }
        }
        MouseScrollDelta::PixelDelta(pixels) => pixels.y / f64::from(cell_height.max(1)),
    }
}

pub(super) fn history_wheel_allowed(modes: Modes, mods: Modifiers, dragging: bool) -> bool {
    !modes.alternate_screen && wheel_mode(modes, mods, dragging) == WheelMode::History
}

pub(crate) fn wheel_ticks(remainder: &mut f64, rows: f64) -> i32 {
    *remainder += rows;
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
mod tests;
