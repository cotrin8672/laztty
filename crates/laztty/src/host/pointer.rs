use super::dividers::{self, SplitDrag};
use super::pointer_capture::{AppButton, DragScrollTransition};
use super::split_motion::PanePixels;
use super::{Host, is_window_drag_chord, open_web_link};
use crate::{
    chrome::ChromeHit,
    wheel_curve::{
        WheelStep, classify_wheel_step, is_notched, wheel_mode, wheel_rows, wheel_ticks,
    },
};
use anyhow::{Context, Result};
use laztty_core::{Modifiers, MouseButton, MouseEvent, MousePixels, SelectionKind};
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
                let (prev_pane, had_link) = self.pointer.on_cursor_left();
                self.chrome_pointer(None);
                if let Some(session) = prev_pane.and_then(|pane| self.session.session(pane)) {
                    session.clear_displayed_pointer();
                }
                if had_link {
                    self.invalidate();
                }
                return Ok(());
            }
            WindowEvent::CursorMoved { position, .. } => {
                let point = client_point(position);
                self.pointer.on_cursor_moved(point);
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
                let Some(point) = self.pointer.position() else {
                    return Ok(());
                };
                let notched = is_notched(delta);
                if !notched {
                    // WebView hit testing may flush a pending paint first.
                    self.wheel_animation = None;
                }
                if !self.pointer.blocks_chrome()
                    && !self.chrome.covers(point)
                    && self.webview_wheel(delta, point)?
                {
                    self.wheel_animation = None;
                    return Ok(());
                }
                let hovered = self.pane_at_pixel(point).map(|(pane, _, _)| pane.id);
                if !self.pointer.has_terminal_gesture()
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
        if self.pointer.cancel_active_capture() == DragScrollTransition::Stopped {
            self.timers.clear_drag();
        }
        self.cancel_dnd_gesture();
    }

    /// Before another pane becomes active, end an application drag in the
    /// pane that received its press. The next active pane receives no release.
    pub(super) fn release_app_button(&mut self) {
        if let Some(held) = self.pointer.take_app_button()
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
                || (!self.overlay.blocks_scroll_phase() && !self.keyboard.composing))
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
        if self.pointer.split_drag().is_some() {
            return false;
        }
        let active = self.session.active_id();
        let target = if self.pointer.has_terminal_gesture() {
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
        if notched && self.animations_enabled && !self.pointer.has_terminal_gesture() {
            self.pointer.clear_pressed_link();
            self.schedule_wheel(pane, rows);
            return true;
        }
        self.wheel_animation = None;
        if session.scroll_precise(rows) {
            self.scroll_pending = true;
            self.pointer.clear_pressed_link();
            self.refresh_hover_position();
            if self.pointer.is_dragging() {
                self.pointer.set_drag_point(point);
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
            self.pointer.finish_split_drag();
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
        match classify_wheel_step(
            wheel_mode(session.modes(), mods, self.pointer.is_dragging()),
            ticks,
            None,
        ) {
            Some(WheelStep::Zoom(steps)) => return self.zoom_by(Some(steps)),
            Some(WheelStep::Mouse { event, count }) => {
                for _ in 0..count {
                    session.mouse_at(event, col, row, mods, pixels)?;
                }
            }
            Some(WheelStep::Alternate { key, count }) => {
                for _ in 0..count {
                    session.key(key, Modifiers::default())?;
                }
            }
            Some(WheelStep::HistoryTicks(steps)) => {
                session.scroll(steps * 3);
                if self.pointer.is_dragging() {
                    self.pointer.set_drag_point(point);
                    self.extend_drag();
                }
            }
            None => (),
        }
        if pane != self.session.active_id() {
            self.invalidate();
        }
        Ok(())
    }

    fn pointer_input(&mut self, input: PointerInput) -> Result<()> {
        // Winit buttons and wheel events use the last CursorMoved position.
        let Some(pt) = self.pointer.position() else {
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
        if let Some(split) = self.pointer.split_drag() {
            match input {
                PointerInput::Move => self.move_split(pt, split)?,
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    self.pointer.finish_split_drag()
                }
                _ => (),
            }
            return Ok(());
        }
        if let Some(grab) = self.pointer.sidebar_drag() {
            self.window.set_cursor(CursorIcon::ColResize);
            match input {
                PointerInput::Move => {
                    if dividers::drag_sidebar(&mut self.renderer, self.size.0, pt.x, grab) {
                        self.relayout_sessions()?;
                        self.invalidate();
                    }
                }
                PointerInput::Button(ElementState::Released, MouseButton::Left) => {
                    self.pointer.finish_sidebar_drag()
                }
                _ => (),
            }
            return Ok(());
        }
        if !self.pointer.has_terminal_gesture()
            && !matches!(input, PointerInput::Wheel(_))
            && !self.chrome.covers(pt)
            && let Some(grab) =
                dividers::sidebar_grab_at(&self.renderer, self.size.0, self.size.2, pt.x)
        {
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
            return Ok(());
        }
        if matches!(
            input,
            PointerInput::Button(ElementState::Released, MouseButton::Left)
        ) && let Some(button) = self.chrome.release(
            self.pointer.is_inside().then_some(pt),
            std::time::Instant::now(),
        ) {
            if let Some(button) = button {
                self.taskbar_order_pending = true;
                crate::chrome::press_window_button(&self.window, self.hwnd, button);
            }
            self.invalidate();
            return Ok(());
        }
        let chrome = (!self.pointer.has_terminal_gesture())
            .then(|| self.chrome.hit(pt))
            .flatten();
        let covered = !self.pointer.has_terminal_gesture() && self.chrome.covers(pt);
        if !self.pointer.has_terminal_gesture()
            && chrome.is_none()
            && (!covered || self.webview_capture.is_some())
            && !matches!(input, PointerInput::Wheel(_))
            && self.webview_pointer(input, pt)?
        {
            return Ok(());
        }
        let mut known_body_cell = None;
        if !self.pointer.has_terminal_gesture() {
            if let Some(hit) = chrome {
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
                return Ok(());
            }
            if covered {
                self.webview_pointer_left();
                if self.pointer.clear_hover() {
                    self.invalidate();
                }
                if let Some(icon) = crate::window_state::chrome_cursor_icon(None, true) {
                    self.window.set_cursor(icon);
                }
                return Ok(());
            }
            if let Some(split) = self.split_at_pointer(pt) {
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
                    let hovered_changed = self.pointer.set_hover(Some(pane.id), Some(local));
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
                self.pointer.clear_hover();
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

pub(super) fn fraction_pixels(fraction: f64, cell_height: u32) -> u32 {
    (fraction * f64::from(cell_height))
        .round()
        .clamp(0., f64::from(cell_height.saturating_sub(1))) as u32
}

pub(crate) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}

#[cfg(test)]
mod tests;
