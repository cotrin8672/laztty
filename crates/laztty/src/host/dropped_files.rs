use laztty_session::PaneId;
mod ole;
#[cfg(test)]
mod tests;

use super::Host;
use crate::dnd::{
    DndHub, PaneLink,
    incoming::{DropData, DropOffer},
    outgoing::DragPlan,
};
use anyhow::Result;
use laztty_core::{DndEvent, DndInput, KittyDropPosition, KittyDropStatus};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP},
        WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG},
    },
};

pub(crate) use ole::DropHost;
pub(super) use ole::Registration;

/// The system drag rectangle around the press point.
pub(crate) fn beyond_drag_threshold(start: POINT, point: POINT) -> bool {
    // SAFETY: Reads system metrics.
    let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (point.x - start.x).abs() > dx.max(1) || (point.y - start.y).abs() > dy.max(1)
}

/// Quote dropped paths for the pane's shell.
pub(crate) fn shell_paste_text(paths: &[PathBuf], program: Option<&str>) -> String {
    let quoting = program.map_or(Quoting::Windows, Quoting::for_program);
    arguments(paths.iter().filter_map(|path| path.to_str()), quoting)
}

/// A WM_DROPFILES message transfers ownership to the window procedure.
pub(super) unsafe fn take_drop(drop: HDROP) -> Option<(POINT, Vec<PathBuf>)> {
    let mut point = POINT::default();
    // SAFETY: Called for the owned message handle. DragQueryPoint reports
    // whether this point is in the receiving window's client area.
    let paths = unsafe {
        let paths = if DragQueryPoint(drop, &mut point) != 0 {
            read_paths(drop)
        } else {
            Vec::new()
        };
        DragFinish(drop);
        paths
    };
    (!paths.is_empty()).then_some((point, paths))
}

/// Copy the names from a borrowed CF_HDROP. The caller still owns the medium.
unsafe fn read_paths(drop: HDROP) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // SAFETY: The caller provides a live HDROP and retains its ownership.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, std::ptr::null_mut(), 0);
            let Some(capacity) = len.checked_add(1).filter(|&capacity| capacity > 1) else {
                continue;
            };
            let mut buf = vec![0; capacity as usize];
            if DragQueryFileW(drop, index, buf.as_mut_ptr(), capacity) != len {
                continue;
            }
            if let Ok(path) = String::from_utf16(&buf[..len as usize])
                && !path.chars().any(char::is_control)
            {
                paths.push(PathBuf::from(path));
            }
        }
    }
    paths
}

struct Gesture {
    id: u64,
    pane: PaneId,
    start: POINT,
    position: KittyDropPosition,
    offered: bool,
}

#[derive(Default)]
pub(crate) struct FileDrag {
    pub(crate) pane: Option<(PaneId, u64)>,
    // A TUI that opts out during this drag must never get a fallback paste.
    pub(crate) protocol_panes: BTreeSet<PaneId>,
    gesture: Option<Gesture>,
    pending_drag: Option<(u64, DragPlan)>,
    next_id: u64,
}

impl FileDrag {
    pub(crate) fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub(crate) fn press(&mut self, start: POINT, pane: PaneId, position: KittyDropPosition) {
        self.gesture = Some(Gesture {
            id: self.next_id(),
            pane,
            start,
            position,
            offered: false,
        });
    }

    pub(crate) fn move_gesture(&mut self, point: POINT) -> Option<(PaneId, DndInput)> {
        let gesture = self.gesture.as_mut()?;
        if gesture.offered || !beyond_drag_threshold(gesture.start, point) {
            return None;
        }
        gesture.offered = true;
        Some((
            gesture.pane,
            DndInput::Gesture {
                gesture: gesture.id,
                position: gesture.position,
            },
        ))
    }

    pub(crate) fn cancel_gesture(&mut self) -> Option<(PaneId, DndInput)> {
        let gesture = self.gesture.take()?;
        gesture.offered.then_some((
            gesture.pane,
            DndInput::CancelGesture {
                gesture: gesture.id,
            },
        ))
    }

    fn owns_gesture(&self, pane: PaneId, id: u64) -> bool {
        self.gesture
            .as_ref()
            .is_some_and(|g| g.offered && (g.pane, g.id) == (pane, id))
    }

    pub(crate) fn handle_event(
        &mut self,
        hub: &DndHub,
        pane: PaneId,
        link: PaneLink,
        event: DndEvent,
    ) {
        match event {
            DndEvent::DragStart {
                generation,
                gesture,
                operations,
                mimes,
                presented,
                machine,
            } => {
                if self.pending_drag.is_some()
                    || hub.dragging()
                    || !self.owns_gesture(pane, gesture)
                {
                    let _ = link.send(DndInput::Started {
                        generation,
                        error: Some("EPERM".into()),
                    });
                    return;
                }
                self.pending_drag = Some((
                    gesture,
                    DragPlan {
                        pane,
                        link,
                        generation,
                        operations,
                        mimes,
                        presented: presented
                            .into_iter()
                            .map(|data| data.map(|data| data.0))
                            .collect(),
                        remote: machine.is_some_and(|machine| machine != crate::dnd::machine_id()),
                    },
                ));
            }
            DndEvent::Read { generation, key } => {
                let _ = link.send(DndInput::ReadError {
                    generation,
                    key,
                    error: "EIO".into(),
                });
            }
            _ => {}
        }
    }

    pub(crate) fn take_drag(&mut self) -> Option<DragPlan> {
        let (gesture, plan) = self.pending_drag.take()?;
        if self.owns_gesture(plan.pane, gesture) {
            return Some(plan);
        }
        let _ = plan.link.send(DndInput::Started {
            generation: plan.generation,
            error: Some("EPERM".into()),
        });
        None
    }

    pub(super) fn forget_pane(&mut self, pane: PaneId) {
        if self
            .pending_drag
            .as_ref()
            .is_some_and(|(_, drag)| drag.pane == pane)
        {
            self.pending_drag = None;
        }
        if self
            .gesture
            .as_ref()
            .is_some_and(|gesture| gesture.pane == pane)
        {
            self.gesture = None;
        }
        if self.pane.is_some_and(|(target, _)| target == pane) {
            self.pane = None;
        }
        self.protocol_panes.remove(&pane);
    }
}

fn accepted(status: KittyDropStatus) -> u8 {
    status.operation()
}

impl DropHost for Host {
    fn drag_over(&mut self, point: Option<POINT>, offer: DropOffer, ops: u8) -> Result<u8> {
        self.move_file_drag(point, offer, ops)
    }

    fn drag_end(&mut self) -> Result<()> {
        self.end_file_drag()
    }

    fn drop_at(&mut self, point: POINT, offer: DropOffer, ops: u8, data: DropData) -> Result<u8> {
        self.cancel_wheel_animation();
        let dropped = self.drop_files_at(point, offer, ops, data);
        let end = self.end_file_drag();
        let accepted = dropped?;
        end?;
        Ok(accepted)
    }
}

impl Host {
    pub(super) fn dnd_hub(&self) -> Arc<DndHub> {
        self.notifications.dnd.clone()
    }

    fn pane_link(&self, pane: PaneId) -> Option<PaneLink> {
        self.session
            .session(pane)
            .map(|session| PaneLink::Direct(session.kitty_dnd_port()))
    }

    /// Requests of panes that need the UI thread: starting a native drag.
    pub(super) fn handle_dnd_events(&mut self) {
        let hub = self.dnd_hub();
        for (pane, event) in hub.take_ui() {
            let Some(link) = self.pane_link(pane) else {
                continue;
            };
            self.file_drag.handle_event(&hub, pane, link, event);
        }
    }

    pub(super) fn cancel_dnd_gesture(&mut self) {
        if let Some((pane, input)) = self.file_drag.cancel_gesture()
            && let Some(link) = self.pane_link(pane)
        {
            let _ = link.send(input);
        }
    }

    /// Offer a drag to the pane once the pressed pointer moves past the drag threshold.
    pub(super) fn dnd_gesture(&mut self, pressed: Option<bool>, point: POINT) -> Result<()> {
        match pressed {
            Some(true) => {
                self.cancel_dnd_gesture();
                if let Some((pane, position)) = self.file_drop_position(point)
                    && !self.file_drop_is_local_ui(pane)
                {
                    self.file_drag.press(point, pane, position);
                }
            }
            Some(false) => self.cancel_dnd_gesture(),
            None => {
                if let Some((pane, input)) = self.file_drag.move_gesture(point)
                    && let Some(link) = self.pane_link(pane)
                {
                    link.send(input)?;
                }
            }
        }
        Ok(())
    }

    fn file_drop_position(&self, point: POINT) -> Option<(PaneId, KittyDropPosition)> {
        let (pane, col, y) = self.pane_at_pixel(point)?;
        let (x, _) = self
            .pane_grid(pane.id, pane.rect)
            .local_pixel((point.x, point.y));
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        let row = (y / self.renderer.cell_size().1).try_into().ok()?;
        Some((pane.id, KittyDropPosition { col, row, x, y }))
    }

    fn file_drop_is_local_ui(&self, pane: PaneId) -> bool {
        pane == self.session.active_id()
            && (self.copy_mode || self.search.is_some() || self.command_palette.is_some())
    }

    fn leave_file_drag_pane(&mut self) -> Result<()> {
        if let Some((pane, _)) = self.file_drag.pane.take()
            && let Some(link) = self.pane_link(pane)
        {
            link.send(DndInput::Leave)?;
        }
        Ok(())
    }

    fn end_file_drag(&mut self) -> Result<()> {
        self.file_drag.protocol_panes.clear();
        self.leave_file_drag_pane()
    }

    fn move_file_drag(&mut self, point: Option<POINT>, offer: DropOffer, ops: u8) -> Result<u8> {
        let destination = point.and_then(|point| self.file_drop_position(point));
        let pane = destination.map(|(pane, _)| pane);
        if pane != self.file_drag.pane.map(|(owner, _)| owner) {
            self.leave_file_drag_pane()?;
        }
        let Some((pane, position)) = destination else {
            return Ok(0);
        };
        let protocol = self.file_drag.protocol_panes.contains(&pane);
        // Shells and local prompts receive dropped paths as a copy.
        let fallback = u8::from(offer.files && ops & 1 != 0);
        if self.file_drop_is_local_ui(pane) {
            self.leave_file_drag_pane()?;
            return Ok(if !self.copy_mode && !protocol {
                fallback
            } else {
                0
            });
        }
        let Some(link) = self.pane_link(pane) else {
            return Ok(0);
        };
        let hover = self
            .file_drag
            .pane
            .map(|(_, id)| id)
            .unwrap_or_else(|| self.file_drag.next_id());
        self.file_drag.pane = Some((pane, hover));
        let status = link
            .send(DndInput::Hover {
                hover,
                position,
                mimes: offer.mimes(),
                operations: ops,
            })?
            .unwrap_or(KittyDropStatus::Disabled);
        if status != KittyDropStatus::Disabled {
            self.file_drag.protocol_panes.insert(pane);
        }
        Ok(match status {
            KittyDropStatus::Disabled if !protocol => fallback,
            status => accepted(status),
        })
    }

    pub(super) fn legacy_file_drop(&mut self, point: POINT, paths: Vec<PathBuf>) -> Result<()> {
        let data = DropData {
            paths,
            ..Default::default()
        };
        DropHost::drop_at(self, point, DropOffer::FILES, 1, data).map(|_| ())
    }

    fn drop_files_at(
        &mut self,
        point: POINT,
        offer: DropOffer,
        ops: u8,
        data: DropData,
    ) -> Result<u8> {
        let Some((pane, position)) = self.file_drop_position(point) else {
            return Ok(0);
        };
        if data.is_empty() {
            return Ok(0);
        }
        if self.file_drag.pane.map(|(owner, _)| owner) != Some(pane) {
            self.leave_file_drag_pane()?;
        }
        let protocol = self.file_drag.protocol_panes.contains(&pane);
        let paths = &data.paths;
        if self.file_drop_is_local_ui(pane) {
            if self.copy_mode || protocol || paths.is_empty() {
                return Ok(0);
            }
            let text = paths
                .iter()
                .filter_map(|path| path.to_str())
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(search) = &mut self.search {
                crate::search::append(search, &text);
            } else if let Some(palette) = &mut self.command_palette {
                palette.type_text(&text);
            }
            self.invalidate();
            return Ok(1);
        }
        let Some(link) = self.pane_link(pane) else {
            return Ok(0);
        };
        let mimes = offer.mimes();
        let hub = self.dnd_hub();
        // Register the transfer before the pane can request data.
        let same_window = hub.dragging();
        let paths = paths.clone();
        let transfer = self.file_drag.next_id();
        crate::dnd::incoming::serve(
            &hub,
            pane,
            transfer,
            link.clone(),
            mimes.clone(),
            data,
            same_window,
        );
        let status = match link.send(DndInput::Drop {
            transfer,
            position,
            mimes,
            operations: ops,
            machine: crate::dnd::machine_id().into(),
        }) {
            Ok(status) => status.unwrap_or(KittyDropStatus::Disabled),
            Err(error) => {
                hub.stop_reader(pane, transfer);
                return Err(error);
            }
        };
        if matches!(status, KittyDropStatus::Copy | KittyDropStatus::Move) {
            // The pane now owns this completed drop until the client reads it.
            self.file_drag.pane = None;
            return Ok(accepted(status));
        }
        hub.stop_reader(pane, transfer);
        if protocol || status == KittyDropStatus::Reject || paths.is_empty() {
            return Ok(0);
        }
        let Some(session) = self.session.session(pane) else {
            return Ok(0);
        };
        let quoting = if session.modes().alternate_screen {
            Quoting::Windows
        } else {
            self.session
                .program(pane)
                .map_or(Quoting::Windows, Quoting::for_program)
        };
        let text = arguments(paths.iter().filter_map(|path| path.to_str()), quoting);
        if pane == self.session.active_id() {
            self.clear_selection();
            self.session.paste(&text)?;
        } else {
            session.clear_selection();
            session.paste(&text)?;
        }
        self.invalidate();
        Ok(1)
    }
}

#[derive(Clone, Copy)]
enum Quoting {
    Windows,
    Nushell,
    PowerShell,
}

impl Quoting {
    fn for_program(program: &str) -> Self {
        let name = Path::new(program)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        match name.to_ascii_lowercase().as_str() {
            "nu" => Self::Nushell,
            "pwsh" | "powershell" => Self::PowerShell,
            _ => Self::Windows,
        }
    }
}

fn arguments<'a>(paths: impl IntoIterator<Item = &'a str>, quoting: Quoting) -> String {
    let mut text = String::new();
    for path in paths {
        if path
            .chars()
            .all(|c| c.is_alphanumeric() || "_.:/\\-".contains(c))
        {
            text.push_str(path);
        } else if matches!(quoting, Quoting::Nushell) && path.contains('\'') {
            text.push('"');
            text.push_str(&path.replace('\\', "\\\\").replace('"', "\\\""));
            text.push('"');
        } else if matches!(quoting, Quoting::Nushell | Quoting::PowerShell) {
            text.push('\'');
            for c in path.chars() {
                if matches!(quoting, Quoting::PowerShell)
                    && matches!(c, '\'' | '‘' | '’' | '‚' | '‛')
                {
                    text.push(c);
                }
                text.push(c);
            }
            text.push('\'');
        } else {
            text.push('"');
            text.push_str(path);
            text.push('"');
        }
        text.push(' ');
    }
    text
}
