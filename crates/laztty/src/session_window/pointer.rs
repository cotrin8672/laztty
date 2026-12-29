use super::{AttachedWindow, scene::Pane};
mod links;
mod selection;
use crate::{
    chrome::{ChromeHit, press_window_button},
    gui::hwnd,
    host::pointer::{client_point, mouse_pixels, shifted_row, terminal_button},
    host::{
        dividers::{self, SplitDrag},
        split_motion::PanePixels,
    },
    session_wire::{Command, Input},
    wheel_curve::{
        WheelMode, WheelStep, classify_wheel_step, is_notched, wheel_lines_per_notch, wheel_mode,
        wheel_rows, wheel_ticks,
    },
};
use anyhow::Result;
use laztty_render::{UiCursor, UiPointer};
use laztty_terminal_api::{
    KittyDropPosition, Modes, Modifiers, MouseButton, MouseEvent, MousePixels,
};
use std::collections::HashMap;
use windows_sys::Win32::Foundation::POINT;
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton as WindowMouseButton, MouseScrollDelta},
    window::CursorIcon,
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PaneClick {
    Focus(u64),
    Inspect(u64),
    CancelPreparation(u64),
}

impl PaneClick {
    fn command(self) -> Command {
        match self {
            Self::Focus(id) => Command::FocusPane(id),
            Self::Inspect(id) => Command::InspectProgram(id),
            Self::CancelPreparation(id) => Command::CancelPreparation(id),
        }
    }
}

#[derive(Default)]
pub(super) struct Pointer {
    links: links::Links,
    clicks: crate::input_state::Clicks,
    selection: Option<selection::Selection>,
    position: Option<POINT>,
    last_position: Option<POINT>,
    press: Option<(MouseButton, Hit)>,
    wheel: Option<(Option<u64>, WheelMode, f64)>,
    presented_history: HashMap<u64, HistoryViewport>,
    /// The icon shown over the window chrome; `None` keeps the window's text cursor.
    chrome_cursor: Option<CursorIcon>,
    /// A layout boundary the left button is dragging.
    drag: Option<Drag>,
    /// The layout revision and time of the last divider move sent. The next
    /// move waits for the server's reply to it, since a command naming an
    /// older layout is rejected.
    divider_sent: Option<(u64, std::time::Instant)>,
    ui_captured: Option<MouseButton>,
    ui_hovering: bool,
    ui_cursor: Option<CursorIcon>,
}

#[derive(Clone, Copy)]
enum Drag {
    /// The sidebar boundary, grabbed this many pixels from its edge.
    Sidebar(i64),
    Split(SplitDrag),
}

impl Drag {
    fn cursor(self) -> CursorIcon {
        match self {
            Self::Split(SplitDrag {
                direction: laztty_session::Direction::Below,
                ..
            }) => CursorIcon::RowResize,
            _ => CursorIcon::ColResize,
        }
    }
}

/// Wait this long for a divider move to reach a new layout before the same
/// layout may be sent another.
const DIVIDER_REPLY_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

struct HistoryViewport {
    scroll_offset: u32,
    screen_revision: u64,
    displacement: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Divider,
    Terminal,
    Chrome,
    Sidebar,
    Body,
}

impl Target {
    fn web(self, dispatch: impl FnOnce() -> bool) -> bool {
        self == Self::Body && dispatch()
    }
}

fn pointer_target(
    pointer: &Pointer,
    chrome: impl FnOnce() -> bool,
    divider: impl FnOnce() -> bool,
    sidebar: impl FnOnce() -> bool,
    web_captured: bool,
    modal: bool,
) -> Target {
    if pointer.drag.is_some() {
        Target::Divider
    } else if pointer.terminal_gesture() {
        Target::Terminal
    } else if web_captured || modal {
        Target::Body
    } else if chrome() {
        Target::Chrome
    } else if pointer.ui_captured.is_some() {
        Target::Sidebar
    } else if divider() {
        Target::Divider
    } else if sidebar() {
        Target::Sidebar
    } else {
        Target::Body
    }
}

fn wheel_reaches_terminal(target: Target) -> bool {
    matches!(target, Target::Terminal | Target::Body)
}

fn ui_wheel_delta(delta: MouseScrollDelta, scale: f32) -> f32 {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => y * 40.0 * scale,
        MouseScrollDelta::PixelDelta(p) => p.y as f32,
    }
}

impl Pointer {
    fn allows_selection(&self, button: MouseButton, mods: Modifiers) -> bool {
        button == MouseButton::Left
            && mods.shift
            && self.selection.is_none()
            && self
                .press
                .is_some_and(|(held, _)| held != MouseButton::Left)
    }

    fn take_button(&mut self, button: MouseButton) -> Option<Hit> {
        let (held, hit) = self.press?;
        if held != button {
            return None;
        }
        self.press = None;
        Some(hit)
    }

    #[cfg(test)]
    fn target(&self, chrome: impl FnOnce() -> bool) -> Target {
        pointer_target(self, chrome, || false, || false, false, false)
    }

    fn divider_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        if self.drag.is_none() {
            return false;
        }
        if (state, button) == (ElementState::Released, MouseButton::Left) {
            self.drag = None;
        }
        true
    }

    // A local selection can coexist with a reported application button.
    fn motion(&self, shift: bool) -> Option<(Option<u64>, MouseEvent)> {
        if let Some((button, last)) = self.press {
            return Some((Some(last.pane), MouseEvent::Move(Some(button))));
        }
        (!shift && self.selection.is_none()).then_some((None, MouseEvent::Move(None)))
    }

    fn wheel_steps(&mut self, pane: Option<u64>, mode: WheelMode, rows: f64) -> i32 {
        let mut remainder = self
            .wheel
            .filter(|(target, previous, _)| *target == pane && *previous == mode)
            .map_or(0., |(_, _, fraction)| fraction);
        let steps = wheel_ticks(&mut remainder, rows);
        self.wheel = Some((pane, mode, remainder));
        steps
    }

    pub(super) fn terminal_gesture(&self) -> bool {
        self.press.is_some() || self.selection.is_some()
    }

    pub(super) fn layout_changed(&mut self) {
        self.links.clear();
        self.selection = None;
        // The server releases every held button before announcing its new
        // layout revision. An up sent after the first new paint would be a
        // duplicate, and the former pane may already have closed.
        self.press = None;
        self.wheel = None;
    }

    pub(super) fn present_history(&mut self, panes: &[Pane], scroll_offsets: &HashMap<u64, u32>) {
        self.presented_history.clear();
        self.presented_history
            .extend(panes.iter().filter_map(|pane| {
                let id = pane.placement.id;
                let viewport = HistoryViewport {
                    scroll_offset: pane.frame.scroll_offset.try_into().ok()?,
                    screen_revision: pane.screen_revision?,
                    displacement: scroll_offsets.get(&id).copied().unwrap_or(0),
                };
                tracing::trace!(target: "laztty::wheel_present", pane = id, rows = viewport.scroll_offset,
                    sub_px = viewport.displacement, "presented history");
                Some((id, viewport))
            }));
    }

    fn copy_output_command(&self, hit: Hit) -> Option<Command> {
        let viewport = self.presented_history.get(&hit.pane)?;
        Some(Command::CopyOutput {
            pane: hit.pane,
            col: hit.col,
            row: shifted_row(
                i64::from(hit.pixels.y),
                hit.pixels.cell_height,
                viewport.displacement,
            ),
            scroll_offset: viewport.scroll_offset,
            screen_revision: viewport.screen_revision,
        })
    }
}

#[derive(Clone, Copy)]
struct Hit {
    pane: u64,
    col: u16,
    row: u16,
    pixels: MousePixels,
    modes: Modes,
}

fn ui_cursor_icon(cursor: UiCursor) -> CursorIcon {
    match cursor {
        UiCursor::Pointer => CursorIcon::Pointer,
        UiCursor::Text => CursorIcon::Text,
        UiCursor::Grab => CursorIcon::Grab,
        UiCursor::Grabbing => CursorIcon::Grabbing,
        UiCursor::NotAllowed => CursorIcon::NotAllowed,
        UiCursor::Move => CursorIcon::Move,
        UiCursor::AllScroll => CursorIcon::AllScroll,
        UiCursor::ResizeColumn => CursorIcon::ColResize,
        UiCursor::ResizeRow => CursorIcon::RowResize,
        UiCursor::ResizeEw => CursorIcon::EwResize,
        UiCursor::ResizeNs => CursorIcon::NsResize,
        UiCursor::ResizeNwse => CursorIcon::NwseResize,
        UiCursor::ResizeNesw => CursorIcon::NeswResize,
        UiCursor::ResizeN => CursorIcon::NResize,
        UiCursor::ResizeE => CursorIcon::EResize,
        UiCursor::ResizeS => CursorIcon::SResize,
        UiCursor::ResizeW => CursorIcon::WResize,
        UiCursor::Alias => CursorIcon::Alias,
        UiCursor::Copy => CursorIcon::Copy,
        UiCursor::Crosshair => CursorIcon::Crosshair,
        UiCursor::Cell => CursorIcon::Cell,
        UiCursor::ZoomIn => CursorIcon::ZoomIn,
        UiCursor::ZoomOut => CursorIcon::ZoomOut,
        UiCursor::Wait => CursorIcon::Wait,
        UiCursor::Help => CursorIcon::Help,
        UiCursor::Progress => CursorIcon::Progress,
        _ => CursorIcon::Default,
    }
}

impl AttachedWindow {
    fn pointer_target(&self) -> Target {
        pointer_target(
            &self.pointer,
            || self.chrome.pressing() || self.chrome_at_pointer().is_some(),
            || self.divider_at_pointer().is_some(),
            || {
                self.pointer
                    .position
                    .is_some_and(|point| self.sidebar_contains(point))
            },
            self.visual.surfaces.captured(),
            self.modal.is_active(),
        )
    }

    pub(super) fn cancel_ui_pointer_state(&mut self) {
        if self.pointer.ui_captured.is_some() || self.pointer.ui_hovering {
            let _ = self.dispatch_ui_pointer(UiPointer::Cancel);
        }
        self.pointer.ui_captured = None;
        self.pointer.ui_hovering = false;
        self.pointer.ui_cursor = None;
        self.chrome_cursor();
    }

    fn web_pointer(
        &mut self,
        target: Target,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
    ) -> bool {
        target.web(|| self.surface_pointer(point, button))
    }

    pub(super) fn move_pointer(&mut self, position: PhysicalPosition<f64>) {
        let point = client_point(position);
        self.pointer.position = Some(point);
        self.chrome_pointer(Some(point));
        if let Some(drag) = self.pointer.drag {
            self.drag_divider(point, drag);
            self.chrome_cursor();
            return;
        }
        let target = self.pointer_target();
        if target == Target::Sidebar {
            self.surface_leave();
            let result = self.dispatch_ui_pointer(UiPointer::Move {
                x: point.x as f32,
                y: point.y as f32,
            });
            self.pointer.ui_hovering = result.consumed;
            self.pointer.ui_cursor = result.consumed.then(|| ui_cursor_icon(result.cursor));
            self.chrome_cursor();
            self.clear_link();
            return;
        }
        if self.pointer.ui_hovering {
            self.surface_leave();
            let _ = self.dispatch_ui_pointer(UiPointer::Leave);
            self.pointer.ui_hovering = false;
            self.pointer.ui_cursor = None;
        }
        self.chrome_cursor();
        if self.modal.is_active()
            || target == Target::Chrome
            || target == Target::Divider
            || self.web_pointer(target, point, None)
        {
            self.clear_link();
            return;
        }
        self.move_dnd_gesture(point);
        self.update_link();
        self.extend_selection(false);
        let mods = self.keys.mods;
        if let Some((held, event)) = self.pointer.motion(mods.shift)
            && let Some(hit) = self.hit(held)
            && (held.is_some() || hit.modes.mouse_reporting)
        {
            if let Some((_, last)) = &mut self.pointer.press {
                *last = hit;
            }
            self.report_mouse(hit, event, mods);
        }
    }

    pub(super) fn enter_pointer(&mut self) {
        // winit 0.30.13 suppresses CursorMoved when WM_MOUSEMOVE is at the
        // same pixel as before WM_MOUSELEAVE, even across a re-entry.
        self.pointer.position = self.pointer.last_position;
        self.update_link();
    }

    pub(super) fn leave_pointer(&mut self) {
        self.surface_leave();
        if self.pointer.ui_captured.is_some() || self.pointer.ui_hovering {
            let event = if self.pointer.ui_captured.is_some() {
                UiPointer::Cancel
            } else {
                UiPointer::Leave
            };
            let _ = self.dispatch_ui_pointer(event);
        }
        self.pointer.ui_captured = None;
        self.pointer.ui_hovering = false;
        self.pointer.ui_cursor = None;
        if let Some(previous) = self.pointer.position.take() {
            self.pointer.last_position = Some(previous);
        }
        self.clear_link();
        self.chrome_pointer(None);
    }

    /// Follow the pointer for the title bar unless a terminal button owns it.
    pub(super) fn chrome_pointer(&mut self, point: Option<POINT>) {
        if crate::window_state::chrome_pointer_moved(
            &mut self.chrome,
            point,
            self.pointer.terminal_gesture() || self.pointer.drag.is_some(),
            std::time::Instant::now(),
        ) {
            self.window.request_redraw();
        }
    }

    /// Like the direct window: a hand over tabs and the arrow over the title
    /// bar overlay and buttons, back to the window's text cursor elsewhere.
    fn chrome_cursor(&mut self) {
        let icon = match self.pointer_target() {
            Target::Divider => Some(
                self.pointer
                    .drag
                    .or_else(|| self.divider_at_pointer())
                    .map_or(CursorIcon::ColResize, Drag::cursor),
            ),
            Target::Terminal => None,
            Target::Chrome => {
                let covered = self.chrome.pressing()
                    || self
                        .pointer
                        .position
                        .is_some_and(|point| self.chrome.covers(point));
                crate::window_state::chrome_cursor_icon(self.chrome_at_pointer(), covered)
            }
            Target::Sidebar => Some(self.pointer.ui_cursor.unwrap_or(CursorIcon::Default)),
            Target::Body => self.pointer.links.active().then_some(CursorIcon::Pointer),
        };
        if std::mem::replace(&mut self.pointer.chrome_cursor, icon) != icon {
            self.window.set_cursor(icon.unwrap_or(CursorIcon::Text));
        }
    }

    #[track_caller]
    pub(super) fn release_pointer(&mut self) {
        self.clear_link();
        self.surface_cancel_drag();
        self.pointer.selection = None;
        self.pointer.drag = None;
        if self.pointer.ui_captured.is_some() || self.pointer.ui_hovering {
            let event = if self.pointer.ui_captured.is_some() {
                UiPointer::Cancel
            } else {
                UiPointer::Leave
            };
            let _ = self.dispatch_ui_pointer(event);
        }
        self.pointer.ui_captured = None;
        self.pointer.ui_hovering = false;
        self.pointer.ui_cursor = None;
        if self.chrome.cancel_press(std::time::Instant::now()) {
            self.window.request_redraw();
        }
        self.cancel_dnd_gesture();
        self.cancel_wheel();
        if let Some((button, last)) = self.pointer.press.take() {
            self.report_mouse(last, MouseEvent::Release(button), Modifiers::default());
        }
        self.pointer.wheel = None;
    }

    /// The server released this view's held buttons when it selected another
    /// pane. A press on the newly selected pane selected it and remains held.
    pub(super) fn pointer_focus_changed(&mut self) {
        if let Some(pane) = self.pointer.selection_pane()
            && Some(pane) != self.active_terminal()
        {
            self.pointer.stop_selection(pane);
        }
        let Some((button, last)) = self.pointer.press else {
            return;
        };
        let Some(scene) = &self.scene else { return };
        if scene.active == last.pane {
            return;
        }
        let visible = scene.contains(last.pane);
        self.pointer.press = None;
        if visible {
            // This press may have reached the server after the switch. The
            // server delivers this only if it still holds the button there.
            self.report_mouse(last, MouseEvent::Release(button), Modifiers::default());
        }
    }

    pub(super) fn mouse_button_at(
        &mut self,
        state: ElementState,
        button: WindowMouseButton,
        point: POINT,
    ) {
        // Hit-test this button at its native position; do not synthesize a hover.
        let previous = self.pointer.position.replace(point);
        self.mouse_button(state, button);
        self.pointer.position = previous;
    }

    pub(super) fn mouse_button(&mut self, state: ElementState, button: WindowMouseButton) {
        let Some(button) = terminal_button(button) else {
            return;
        };
        if self.intercept_button(state, button) {
            return;
        }
        let target = self.pointer_target();
        if target == Target::Sidebar {
            self.sidebar_button(state, button);
            return;
        }
        if self.release_ui_capture(state, button) {
            return;
        }
        self.target_button(target, state, button);
    }

    fn intercept_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        if self.pointer.divider_button(state, button) {
            self.chrome_cursor();
            return true;
        }
        if state == ElementState::Pressed
            && !self.pointer.terminal_gesture()
            && button == MouseButton::Left
            && crate::host::is_window_drag_chord(self.keys.mods, self.super_pressed)
            && self.window.is_resizable()
            && self.window.fullscreen().is_none()
        {
            self.blur_surface();
            self.release_pointer();
            if let Err(error) = self.window.drag_window() {
                self.show_notice(format!("drag terminal window: {error}"));
            }
            return true;
        }
        if self.modal.has_palette() {
            if button == MouseButton::Left {
                self.palette_click(state);
            }
            return true;
        }
        self.modal.is_active()
    }

    fn sidebar_button(&mut self, state: ElementState, button: MouseButton) {
        if !matches!(button, MouseButton::Left | MouseButton::Middle)
            || self.pointer.ui_captured.is_some_and(|held| held != button)
        {
            return;
        }
        if state == ElementState::Pressed {
            self.blur_surface();
        }
        let event = match (state, self.pointer.position) {
            (_, Some(point)) if button == MouseButton::Middle => UiPointer::Middle {
                x: point.x as f32,
                y: point.y as f32,
                down: state == ElementState::Pressed,
            },
            (ElementState::Pressed, Some(point)) => UiPointer::Down {
                x: point.x as f32,
                y: point.y as f32,
            },
            (ElementState::Released, Some(point)) => UiPointer::Up {
                x: point.x as f32,
                y: point.y as f32,
            },
            (ElementState::Released, None) if self.pointer.ui_captured.is_some() => {
                UiPointer::Cancel
            }
            _ => return,
        };
        let result = self.dispatch_ui_pointer(event);
        self.pointer.ui_cursor = result.consumed.then(|| ui_cursor_icon(result.cursor));
        if state == ElementState::Pressed {
            self.pointer.ui_captured = result.consumed.then_some(button);
            self.pointer.ui_hovering = result.consumed;
        } else {
            self.pointer.ui_captured = None;
            self.pointer.ui_hovering = result.consumed;
        }
        self.chrome_cursor();
    }

    fn release_ui_capture(&mut self, state: ElementState, button: MouseButton) -> bool {
        if !(self.pointer.ui_captured == Some(button) && state == ElementState::Released) {
            return false;
        }
        let _ = self.dispatch_ui_pointer(UiPointer::Cancel);
        self.pointer.ui_captured = None;
        self.pointer.ui_hovering = false;
        self.pointer.ui_cursor = None;
        self.chrome_cursor();
        true
    }

    fn target_button(&mut self, target: Target, state: ElementState, button: MouseButton) {
        if target == Target::Chrome {
            // A real button wins. A masked area without a hit still
            // allows a captured WebView to receive its release.
            if state == ElementState::Released {
                self.surface_cancel_drag();
            }
        } else if let Some(point) = self.pointer.position
            && self.web_pointer(target, point, Some((state, button)))
        {
            return;
        }
        let mods = self.keys.mods;
        if matches!(target, Target::Body | Target::Divider)
            && button == MouseButton::Left
            && state == ElementState::Pressed
            && let Some(drag) = self.divider_at_pointer()
        {
            self.cancel_wheel();
            self.cancel_dnd_gesture();
            self.pointer.divider_sent = None;
            self.pointer.drag = Some(drag);
            return;
        }
        if state == ElementState::Released {
            self.release_button(button, mods);
            return;
        }
        if target != Target::Terminal || self.pointer.allows_selection(button, mods) {
            self.press_button(button, mods);
        }
    }

    fn release_button(&mut self, button: MouseButton, mods: Modifiers) {
        if button == MouseButton::Left {
            self.cancel_dnd_gesture();
            if self.extend_selection(true) {
                return;
            }
            // After CursorLeft the position is unknown; the release still
            // ends the press and schedules the dismissal.
            if let Some(released) = self
                .chrome
                .release(self.pointer.position, std::time::Instant::now())
            {
                if let (Some(button), Ok(hwnd)) = (released, hwnd(&self.window)) {
                    press_window_button(&self.window, hwnd, button);
                }
                self.window.request_redraw();
                return;
            }
        }
        if let Some(last) = self.pointer.take_button(button) {
            let hit = self.hit(Some(last.pane)).unwrap_or(last);
            self.report_mouse(hit, MouseEvent::Release(button), mods);
        }
    }

    fn press_button(&mut self, button: MouseButton, mods: Modifiers) {
        self.cancel_wheel();
        if !self.pointer.terminal_gesture()
            && let Some(hit) = self.chrome_at_pointer()
        {
            // The sidebar selects this view's tab; other views keep their own.
            if let (ChromeHit::Button(window_button), MouseButton::Left) = (hit, button) {
                self.chrome.press(window_button);
            }
            return;
        }
        let held = self.pointer.press.map(|(_, hit)| hit.pane);
        let Some(hit) = self.hit(held) else {
            if held.is_none()
                && self.layout_displayed()
                && let Some(point) = self.pointer.position
                && !self.chrome.covers(point)
                && let Some(click) = self.focus_target(point, button == MouseButton::Left)
            {
                self.send(click.command());
            }
            return;
        };
        if self.active_pane() != Some(hit.pane) {
            self.send(Command::FocusPane(hit.pane));
        }
        if self.history_active() {
            return;
        }
        if button == MouseButton::Left
            && mods.ctrl
            && mods.alt
            && !mods.shift
            && !hit.modes.mouse_reporting
        {
            if let Some(command) = self.pointer.copy_output_command(hit) {
                self.send(command);
            }
            return;
        }
        if button == MouseButton::Left
            && let Some(point) = self.pointer.position
        {
            self.press_dnd_gesture(point, hit.pane, hit.drop_position());
        }
        if !crate::window_state::report_mouse_press(
            hit.modes.mouse_reporting,
            self.options.report_unmodified_auxiliary_buttons,
            mods,
            button,
        ) {
            if button == MouseButton::Left {
                self.start_selection(hit, mods);
            }
            return;
        }
        if let Some((held, last)) = self.pointer.press.replace((button, hit)) {
            self.report_mouse(last, MouseEvent::Release(held), mods);
        }
        self.report_mouse(hit, MouseEvent::Press(button), mods);
    }

    pub(super) fn mouse_wheel(&mut self, delta: MouseScrollDelta) -> Result<()> {
        if let Some((pane, _)) = self.modal.history() {
            let rows = wheel_rows(
                delta,
                self.visual.renderer.cell_size().1,
                self.options.wheel_scroll_lines,
            );
            let lines = self
                .pointer
                .wheel_steps(Some(pane), WheelMode::History, rows);
            if lines != 0 {
                self.input_at(pane, Input::Scroll(lines));
            }
            return Ok(());
        }
        if let Some(palette) = self.modal.palette_mut() {
            let rows = wheel_rows(delta, self.visual.renderer.cell_size().1, 1);
            let ticks = self.pointer.wheel_steps(None, WheelMode::History, rows);
            palette.move_by(-(ticks as isize));
            self.window.request_redraw();
            return Ok(());
        }
        let target = self.pointer_target();
        if target == Target::Sidebar {
            if let Some(point) = self.pointer.position {
                let scale = self.size.2 as f32 / 96.0;
                let delta_y = ui_wheel_delta(delta, scale);
                let result = self.dispatch_ui_pointer(UiPointer::Wheel {
                    x: point.x as f32,
                    y: point.y as f32,
                    delta_y,
                });
                self.pointer.ui_cursor = result.consumed.then(|| ui_cursor_icon(result.cursor));
                self.chrome_cursor();
            }
            return Ok(());
        }
        if !wheel_reaches_terminal(target) {
            return Ok(());
        }
        if let Some(point) = self.pointer.position
            && target.web(|| self.surface_wheel(delta, point))
        {
            return Ok(());
        }
        let held = self
            .pointer
            .selection_pane()
            .or_else(|| self.pointer.press.map(|(_, hit)| hit.pane));
        let Some(hit) = self.hit(held) else {
            return Ok(());
        };
        self.clear_link();
        let mods = self.keys.mods;
        let mode = wheel_mode(hit.modes, mods, false);
        let lines_per_notch = wheel_lines_per_notch(mode, self.options.wheel_scroll_lines);
        let rows = wheel_rows(delta, hit.pixels.cell_height, lines_per_notch);
        if mode == WheelMode::History && !hit.modes.alternate_screen {
            self.pointer.wheel = None;
            self.scroll_history(hit.pane, rows, is_notched(delta));
            return Ok(());
        }
        self.cancel_wheel();
        let steps = self.pointer.wheel_steps(Some(hit.pane), mode, rows);
        match classify_wheel_step(mode, steps, Some(32)) {
            Some(WheelStep::Zoom(steps)) => self.zoom_by(Some(steps))?,
            Some(WheelStep::HistoryTicks(steps)) => self.input_at(hit.pane, Input::Scroll(steps)),
            Some(WheelStep::Mouse { event, count }) => {
                for _ in 0..count {
                    self.report_mouse(hit, event, mods);
                }
            }
            Some(WheelStep::Alternate { key, count }) => {
                for _ in 0..count {
                    self.input_at(hit.pane, Input::Key(key, Modifiers::default()));
                }
            }
            None => (),
        }
        Ok(())
    }

    fn palette_click(&mut self, state: ElementState) {
        let grid = self.palette_grid();
        let cell = self.visual.renderer.cell_size();
        let (col, row) = self
            .pointer
            .position
            .and_then(|point| {
                let scene = self.scene.as_ref()?;
                let pane = scene.placements().find(|p| p.id == scene.active)?;
                let pixels = PanePixels::displayed(
                    self.presented_split.as_ref(),
                    pane,
                    self.body_grid(),
                    cell,
                );
                palette_cell(point, pixels.origin, cell)
            })
            .unwrap_or((u16::MAX, u16::MAX));
        let Some(palette) = self.modal.palette_mut() else {
            return;
        };
        if state == ElementState::Pressed {
            palette.press(col, row, grid);
        } else {
            let (dismiss, action) = palette.release(col, row, grid);
            if let Some(action) = action {
                self.palette_action(action);
            } else if dismiss {
                self.modal.close_palette();
            }
        }
        self.window.request_redraw();
    }

    fn report_mouse(&mut self, hit: Hit, event: MouseEvent, mods: Modifiers) {
        self.input_at(
            hit.pane,
            Input::Mouse {
                event,
                col: hit.col,
                row: hit.row,
                mods,
                pixels: hit.pixels,
            },
        );
    }

    // A waiting pane accepts focus without offering terminal mouse, drop or history targets.
    fn focus_target(&self, point: POINT, primary: bool) -> Option<PaneClick> {
        let point = (point.x, point.y);
        let split = self.presented_split.as_ref();
        if let Some(id) = split.and_then(|motion| motion.retained_source_at(point)) {
            return (Some(id) != self.active_pane()).then_some(PaneClick::Focus(id));
        }
        let body = self.body_grid();
        let cell = self.visual.renderer.cell_size();
        self.scene
            .as_ref()?
            .dormant_at(split, body, cell, point, primary)
    }

    fn hit(&self, held_pane: Option<u64>) -> Option<Hit> {
        self.hit_at(self.pointer.position?, held_pane)
    }

    fn hit_at(&self, point: POINT, held_pane: Option<u64>) -> Option<Hit> {
        if !self.layout_displayed() {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let POINT { x, y } = point;
        if held_pane.is_none() && self.chrome.covers(point) {
            return None;
        }
        let cell = self.visual.renderer.cell_size();
        let body = self.body_grid();
        let point = (x, y);
        if held_pane.is_none()
            && !(u32::try_from(point.0).is_ok_and(|x| x < body.viewport.0)
                && u32::try_from(point.1).is_ok_and(|y| y < body.viewport.1))
        {
            return None;
        }
        scene
            .panes
            .iter()
            .filter(|pane| held_pane.is_none_or(|id| id == pane.placement.id))
            .find_map(|pane| {
                let rect = pane.placement.rect;
                let pixels = PanePixels::live_terminal(
                    self.presented_split.as_ref(),
                    pane.placement,
                    body,
                    cell,
                )?;
                if held_pane.is_none() && !pixels.contains(point) {
                    return None;
                }
                let grid = laztty_render::GridPlacement {
                    origin: pixels.origin,
                    ..body
                };
                let (x, y) = grid.local_pixel(point);
                let w = i64::from(cell.0) * i64::from(rect.w.min(pane.frame.cols));
                let h = i64::from(cell.1) * i64::from(rect.h.min(pane.frame.rows));
                if w == 0
                    || h == 0
                    || (held_pane.is_none() && !(x >= 0 && x < w && y >= 0 && y < h))
                {
                    return None;
                }
                let pixels = mouse_pixels((x.min(w - 1), y.min(h - 1)), cell);
                Some(Hit {
                    pane: pane.placement.id,
                    col: (pixels.x / cell.0) as u16,
                    row: (pixels.y / cell.1) as u16,
                    pixels,
                    modes: pane.frame.modes,
                })
            })
    }

    pub(super) fn drop_position(&self, point: POINT) -> Option<(u64, KittyDropPosition)> {
        if self.modal.has_palette() || self.surface_target(point).is_some() {
            return None;
        }
        let hit = self.hit_at(point, None)?;
        Some((hit.pane, hit.drop_position()))
    }

    /// The sidebar or split boundary under the pointer. Not over the title bar
    /// overlay, the window buttons, or while a split is animating.
    fn divider_at_pointer(&self) -> Option<Drag> {
        let point = self.pointer.position?;
        if self.chrome.covers(point) {
            return None;
        }
        if let Some(grab) =
            dividers::sidebar_grab_at(&self.visual.renderer, self.size.0, self.size.2, point.x)
        {
            return Some(Drag::Sidebar(grab));
        }
        let scene = self.scene.as_ref()?;
        if !self.layout_displayed()
            || self
                .presented_split
                .as_ref()
                .is_some_and(|split| split.contains((point.x, point.y)))
        {
            return None;
        }
        let (col, row) = self.body_cell(point);
        let panes: Vec<_> = scene.placements().collect();
        dividers::split_at_cell(
            &panes,
            scene.grid,
            (col.try_into().ok()?, row.try_into().ok()?),
        )
        .map(Drag::Split)
    }

    fn body_cell(&self, point: POINT) -> (i64, i64) {
        let (cw, ch) = self.visual.renderer.cell_size();
        let (x, y) = self.body_grid().local_pixel((point.x, point.y));
        (x.div_euclid(i64::from(cw)), y.div_euclid(i64::from(ch)))
    }

    fn drag_divider(&mut self, point: POINT, drag: Drag) {
        match drag {
            Drag::Sidebar(grab) => {
                if dividers::drag_sidebar(&mut self.visual.renderer, self.size.0, point.x, grab) {
                    self.place_sidebar_ui();
                    if let Err(error) = self.resize() {
                        self.show_notice(format!("{error:#}"));
                    }
                }
            }
            Drag::Split(split) => {
                let Some(scene) = &self.scene else { return };
                let Some(pane) = scene.placements().find(|pane| pane.id == split.pane) else {
                    self.pointer.drag = None;
                    return;
                };
                let cells = dividers::split_delta(split, pane.rect, self.body_cell(point));
                let revision = scene.layout_revision;
                let waiting = self.pointer.divider_sent.is_some_and(|(sent, at)| {
                    sent == revision && at.elapsed() < DIVIDER_REPLY_WAIT
                });
                if cells == 0 || waiting || !self.layout_displayed() {
                    return;
                }
                let direction = split.direction;
                if self.send(Command::AdjustPane {
                    pane: split.pane,
                    direction,
                    cells,
                }) {
                    self.pointer.divider_sent = Some((revision, std::time::Instant::now()));
                }
            }
        }
    }

    fn chrome_at_pointer(&self) -> Option<ChromeHit> {
        let hit = self.chrome.hit(self.pointer.position?)?;
        // Tab rows map to the displayed scene; buttons work at any time.
        (matches!(hit, ChromeHit::Button(_)) || self.layout_displayed()).then_some(hit)
    }

    /// The revealed Maximize button, reported to Windows for snap layouts.
    pub(crate) fn maximize_hit(&self, point: POINT) -> bool {
        crate::window_state::chrome_maximize_hit(
            &self.window,
            &self.chrome,
            self.pointer.terminal_gesture() || self.pointer.drag.is_some(),
            point,
        )
    }

    /// The revealed title bar around its buttons drags the window.
    pub(crate) fn caption_hit(&self, point: POINT) -> bool {
        crate::window_state::chrome_caption_hit(
            &self.window,
            &self.chrome,
            self.pointer.terminal_gesture() || self.pointer.drag.is_some(),
            point,
        )
    }
}

fn palette_cell(point: POINT, origin: (i32, i32), cell: (u32, u32)) -> Option<(u16, u16)> {
    let x = u32::try_from(point.x.checked_sub(origin.0)?).ok()?;
    let y = u32::try_from(point.y.checked_sub(origin.1)?).ok()?;
    Some((
        u16::try_from(x / cell.0).ok()?,
        u16::try_from(y / cell.1).ok()?,
    ))
}

impl Hit {
    fn drop_position(self) -> KittyDropPosition {
        KittyDropPosition {
            col: self.col,
            row: self.row,
            x: self.pixels.x,
            y: self.pixels.y,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_wire;

    #[test]
    fn palette_click_rejects_points_before_pane_origin() {
        assert_eq!(
            palette_cell(POINT { x: 9, y: 20 }, (10, 20), (10, 20)),
            None
        );
        assert_eq!(
            palette_cell(POINT { x: 10, y: 20 }, (10, 20), (10, 20)),
            Some((0, 0))
        );
    }

    #[test]
    fn modal_wheel_keeps_partial_steps_only_for_the_same_target_and_mode() {
        let mut pointer = Pointer::default();
        let half = |pointer: &mut Pointer, pane, mode| pointer.wheel_steps(pane, mode, 0.5);
        assert_eq!(half(&mut pointer, Some(0), WheelMode::Mouse), 0);
        assert_eq!(half(&mut pointer, Some(0), WheelMode::History), 0);
        assert_eq!(half(&mut pointer, None, WheelMode::History), 0);
        assert_eq!(half(&mut pointer, Some(0), WheelMode::History), 0);
        assert_eq!(half(&mut pointer, Some(1), WheelMode::History), 0);
        assert_eq!(half(&mut pointer, Some(1), WheelMode::History), 1);
    }

    #[test]
    fn ui_wheel_delta_scales_line_steps_with_dpi() {
        assert_eq!(
            ui_wheel_delta(MouseScrollDelta::LineDelta(0., 1.), 1.5),
            60.0
        );
        assert_eq!(
            ui_wheel_delta(
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., 7.)),
                1.5
            ),
            7.0
        );
    }

    #[test]
    fn pending_click_requests_only_inspection_and_focus_never_prompts() {
        assert!(matches!(
            PaneClick::Inspect(7).command(),
            Command::InspectProgram(7)
        ));
        assert!(matches!(
            PaneClick::CancelPreparation(7).command(),
            Command::CancelPreparation(7)
        ));
        assert!(matches!(
            PaneClick::Focus(7).command(),
            Command::FocusPane(7)
        ));
    }

    #[test]
    fn history_copy_uses_the_presented_phase_and_can_address_the_preceding_row() {
        let pointer = Pointer {
            presented_history: HashMap::from([
                (
                    1,
                    HistoryViewport {
                        scroll_offset: 12,
                        screen_revision: 41,
                        displacement: 7,
                    },
                ),
                (
                    2,
                    HistoryViewport {
                        scroll_offset: 0,
                        screen_revision: 42,
                        displacement: 0,
                    },
                ),
            ]),
            ..Pointer::default()
        };
        for (pane, y, expected) in [(1, 6, -1), (1, 7, 0), (1, 26, 0), (1, 27, 1), (2, 6, 0)] {
            let hit = Hit {
                pane,
                col: 0,
                row: u16::try_from(y / 20).unwrap(),
                pixels: mouse_pixels((0, y), (10, 20)),
                modes: Modes::default(),
            };
            let mut wire = Vec::new();
            session_wire::write(&mut wire, &pointer.copy_output_command(hit).unwrap()).unwrap();
            let (offset, revision) = if pane == 1 { (12, 41) } else { (0, 42) };
            let selected = pointer
                .selection_hit(hit, laztty_terminal_api::SelectionGesture::Start)
                .unwrap();
            assert_eq!(
                (
                    selected.row,
                    selected.scroll_offset,
                    selected.screen_revision
                ),
                (expected, offset, revision)
            );
            assert!(!selected.right);
            assert!(matches!(
                session_wire::read::<Command>(&mut wire.as_slice()).unwrap(),
                Command::CopyOutput { row, scroll_offset, screen_revision, .. }
                    if (row, scroll_offset, screen_revision) == (expected, offset, revision)
            ));
        }
    }
}
