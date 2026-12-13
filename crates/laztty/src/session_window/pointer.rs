use super::{AttachedWindow, scene::Pane};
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
        WheelMode, WheelStep, classify_wheel_step, is_notched, wheel_mode, wheel_rows, wheel_ticks,
    },
};
use anyhow::Result;
use laztty_core::{KittyDropPosition, Modes, Modifiers, MouseButton, MouseEvent, MousePixels};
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
    ConfirmShell(u64),
}

impl PaneClick {
    fn command(self, confirm: impl FnOnce() -> bool) -> Option<Command> {
        match self {
            Self::Focus(id) => Some(Command::FocusPane(id)),
            Self::ConfirmShell(id) => confirm().then_some(Command::UseShell(id)),
        }
    }
}

fn confirm_shell(owner: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL, MessageBoxW,
    };
    // SAFETY: The owner is the live attached window and both strings are static UTF-16.
    unsafe {
        MessageBoxW(
            owner,
            windows_sys::w!(
                "App resume is unavailable in this version.\n\nDiscard the saved resume request and open a local shell instead?\nCancel keeps the request pending."
            ),
            windows_sys::w!("laztty - Resume pending"),
            MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDOK
    }
}

#[derive(Default)]
pub(super) struct Pointer {
    position: Option<POINT>,
    press: Option<(MouseButton, Hit)>,
    wheel: Option<(u64, WheelMode, f64)>,
    presented_history: HashMap<u64, HistoryViewport>,
    /// The icon shown over the window chrome; `None` keeps the window's text cursor.
    chrome_cursor: Option<CursorIcon>,
    /// A layout boundary the left button is dragging.
    drag: Option<Drag>,
    /// The layout revision and time of the last divider move sent. The next
    /// move waits for the server's reply to it, since a command naming an
    /// older layout is rejected.
    divider_sent: Option<(u64, std::time::Instant)>,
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

impl Pointer {
    pub(super) fn layout_changed(&mut self) {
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

impl AttachedWindow {
    pub(super) fn move_pointer(&mut self, position: PhysicalPosition<f64>) {
        let point = client_point(position);
        self.pointer.position = Some(point);
        self.chrome_pointer(Some(point));
        if let Some(drag) = self.pointer.drag {
            self.drag_divider(point, drag);
            self.chrome_cursor();
            return;
        }
        self.chrome_cursor();
        self.move_dnd_gesture(point);
        let mods = self.keys.mods;
        if let Some((button, last)) = self.pointer.press {
            if let Some(hit) = self.hit(Some(last.pane)) {
                self.pointer.press = Some((button, hit));
                self.report_mouse(hit, MouseEvent::Move(Some(button)), mods);
            }
        } else if !mods.shift
            && let Some(hit) = self.hit(None)
            && hit.modes.mouse_reporting
        {
            self.report_mouse(hit, MouseEvent::Move(None), mods);
        }
    }

    pub(super) fn leave_pointer(&mut self) {
        self.pointer.position = None;
        self.chrome_pointer(None);
    }

    /// Follow the pointer for the title bar unless a terminal button owns it.
    pub(super) fn chrome_pointer(&mut self, point: Option<POINT>) {
        if crate::window_state::chrome_pointer_moved(
            &mut self.chrome,
            point,
            self.pointer.press.is_some(),
            std::time::Instant::now(),
        ) {
            self.window.request_redraw();
        }
    }

    /// Like the direct window: a hand over tabs and the arrow over the title
    /// bar overlay and buttons, back to the window's text cursor elsewhere.
    fn chrome_cursor(&mut self) {
        let icon = self
            .pointer
            .press
            .is_none()
            .then(|| {
                if let Some(drag) = self.pointer.drag.or_else(|| self.divider_at_pointer()) {
                    Some(drag.cursor())
                } else {
                    let covered = self
                        .pointer
                        .position
                        .is_some_and(|point| self.chrome.covers(point));
                    crate::window_state::chrome_cursor_icon(self.chrome_at_pointer(), covered)
                }
            })
            .flatten();
        if std::mem::replace(&mut self.pointer.chrome_cursor, icon) != icon {
            self.window.set_cursor(icon.unwrap_or(CursorIcon::Text));
        }
    }

    pub(super) fn release_pointer(&mut self) {
        self.pointer.drag = None;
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

    pub(super) fn mouse_button(&mut self, state: ElementState, button: WindowMouseButton) {
        let Some(button) = terminal_button(button) else {
            return;
        };
        let mods = self.keys.mods;
        if button == MouseButton::Left {
            if state == ElementState::Released && self.pointer.drag.take().is_some() {
                self.chrome_cursor();
                return;
            }
            if state == ElementState::Pressed
                && self.pointer.press.is_none()
                && let Some(drag) = self.divider_at_pointer()
            {
                self.cancel_wheel();
                self.cancel_dnd_gesture();
                self.pointer.divider_sent = None;
                self.pointer.drag = Some(drag);
                return;
            }
        }
        if state == ElementState::Released {
            if button == MouseButton::Left {
                self.cancel_dnd_gesture();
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
            if let Some((held, last)) = self.pointer.press.filter(|(held, _)| *held == button) {
                self.pointer.press = None;
                let hit = self.hit(Some(last.pane)).unwrap_or(last);
                self.report_mouse(hit, MouseEvent::Release(held), mods);
            }
            return;
        }
        self.cancel_wheel();
        if let Some(hit) = self.chrome_at_pointer() {
            // The sidebar selects this view's tab; other views keep their own.
            match (hit, button) {
                (ChromeHit::Tab(tab), MouseButton::Left) => {
                    self.send(Command::FocusTab(tab));
                }
                (ChromeHit::Button(window_button), MouseButton::Left) => {
                    self.chrome.press(window_button);
                }
                _ => (),
            }
            return;
        }
        let Some(hit) = self.hit(None) else {
            if self.layout_displayed()
                && let Some(point) = self.pointer.position
                && !self.chrome.covers(point)
                && let Some(click) = self.focus_target(point, button == MouseButton::Left)
                && let Some(command) = click.command(|| hwnd(&self.window).is_ok_and(confirm_shell))
            {
                self.send(command);
            }
            return;
        };
        if self.active_pane() != Some(hit.pane) {
            self.send(Command::FocusPane(hit.pane));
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
            return;
        }
        if let Some((held, last)) = self.pointer.press.replace((button, hit)) {
            self.report_mouse(last, MouseEvent::Release(held), mods);
        }
        self.report_mouse(hit, MouseEvent::Press(button), mods);
    }

    pub(super) fn mouse_wheel(&mut self, delta: MouseScrollDelta) -> Result<()> {
        let Some(hit) = self.hit(None) else {
            return Ok(());
        };
        let mods = self.keys.mods;
        let mode = wheel_mode(hit.modes, mods, false);
        let rows = wheel_rows(delta, hit.pixels.cell_height, mode == WheelMode::History);
        if mode == WheelMode::History && !hit.modes.alternate_screen {
            self.pointer.wheel = None;
            self.scroll_history(hit.pane, rows, is_notched(delta));
            return Ok(());
        }
        self.cancel_wheel();
        let mut remainder = self
            .pointer
            .wheel
            .filter(|(pane, previous, _)| *pane == hit.pane && *previous == mode)
            .map_or(0., |(_, _, fraction)| fraction);
        let steps = wheel_ticks(&mut remainder, rows);
        self.pointer.wheel = Some((hit.pane, mode, remainder));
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
        let cell = self.renderer.cell_size();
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
        let cell = self.renderer.cell_size();
        let body = self.body_grid();
        let point = (x, y);
        if held_pane.is_none()
            && (point.0 < 0
                || point.1 < 0
                || point.0 as u32 >= body.viewport.0
                || point.1 as u32 >= body.viewport.1)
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
            dividers::sidebar_grab_at(&self.renderer, self.size.0, self.size.2, point.x)
        {
            return Some(Drag::Sidebar(grab));
        }
        let scene = self.scene.as_ref()?;
        if !self.layout_displayed()
            || !self.client.supports_adjust_pane()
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
        let (cw, ch) = self.renderer.cell_size();
        let (x, y) = self.body_grid().local_pixel((point.x, point.y));
        (x.div_euclid(i64::from(cw)), y.div_euclid(i64::from(ch)))
    }

    fn drag_divider(&mut self, point: POINT, drag: Drag) {
        match drag {
            Drag::Sidebar(grab) => {
                if dividers::drag_sidebar(&mut self.renderer, self.size.0, point.x, grab)
                    && let Err(error) = self.resize()
                {
                    self.show_notice(format!("{error:#}"));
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
            self.pointer.press.is_some(),
            point,
        )
    }

    /// The revealed title bar around its buttons drags the window.
    pub(crate) fn caption_hit(&self, point: POINT) -> bool {
        crate::window_state::chrome_caption_hit(
            &self.window,
            &self.chrome,
            self.pointer.press.is_some(),
            point,
        )
    }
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
    fn pending_shell_requires_confirmation_and_focus_never_prompts() {
        assert!(PaneClick::ConfirmShell(7).command(|| false).is_none());
        assert!(matches!(
            PaneClick::ConfirmShell(7).command(|| true),
            Some(Command::UseShell(7))
        ));
        assert!(matches!(
            PaneClick::Focus(7).command(|| panic!("unexpected prompt")),
            Some(Command::FocusPane(7))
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
                row: (y / 20) as u16,
                pixels: mouse_pixels((0, y), (10, 20)),
                modes: Modes::default(),
            };
            let mut wire = Vec::new();
            session_wire::write(&mut wire, &pointer.copy_output_command(hit).unwrap()).unwrap();
            let (offset, revision) = if pane == 1 { (12, 41) } else { (0, 42) };
            assert!(matches!(
                session_wire::read::<Command>(&mut wire.as_slice()).unwrap(),
                Command::CopyOutput { row, scroll_offset, screen_revision, .. }
                    if (row, scroll_offset, screen_revision) == (expected, offset, revision)
            ));
        }
    }
}
