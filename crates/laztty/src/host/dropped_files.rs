use laztty_session::PaneId;
mod ole;
#[cfg(test)]
mod tests;

use crate::dnd::{DndHub, PaneLink, incoming::DropOffer, outgoing::DragPlan};
use anyhow::Result;
use laztty_core::{DndEvent, DndInput, KittyDropPosition};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG},
};

pub(crate) use ole::DropHost;
pub(super) use ole::Registration;

fn exceeds_drag_threshold(start: POINT, point: POINT, (dx, dy): (i32, i32)) -> bool {
    (point.x - start.x).abs() > dx.max(1) || (point.y - start.y).abs() > dy.max(1)
}

/// Quote dropped paths for the pane's shell.
pub(crate) fn shell_paste_text(paths: &[PathBuf], program: Option<&str>) -> String {
    let quoting = program.map_or(Quoting::Windows, Quoting::for_program);
    arguments(paths.iter().filter_map(|path| path.to_str()), quoting)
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

    pub(crate) fn hover(
        &mut self,
        pane: PaneId,
        position: KittyDropPosition,
        offer: DropOffer,
        operations: u8,
    ) -> (u64, DndInput) {
        let hover = self
            .pane
            .map(|(_, id)| id)
            .unwrap_or_else(|| self.next_id());
        self.pane = Some((pane, hover));
        let input = DndInput::Hover {
            hover,
            position,
            mimes: offer.mimes(),
            operations,
        };
        (hover, input)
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
        // SAFETY: Reads system metrics.
        let threshold = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
        self.move_gesture_within(point, threshold)
    }

    pub(crate) fn move_gesture_within(
        &mut self,
        point: POINT,
        threshold: (i32, i32),
    ) -> Option<(PaneId, DndInput)> {
        let gesture = self.gesture.as_mut()?;
        if gesture.offered || !exceeds_drag_threshold(gesture.start, point, threshold) {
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

    pub(crate) fn handle_hub_events(
        &mut self,
        hub: &DndHub,
        mut link_for: impl FnMut(PaneId) -> Option<PaneLink>,
    ) {
        for (pane, event) in hub.take_ui() {
            if let Some(link) = link_for(pane) {
                self.handle_event(hub, pane, link, event);
            }
        }
    }

    pub(crate) fn cancel_gesture_with(
        &mut self,
        link_for: impl FnOnce(PaneId) -> Option<PaneLink>,
    ) {
        if let Some((pane, input)) = self.cancel_gesture()
            && let Some(link) = link_for(pane)
        {
            let _ = link.send(input);
        }
    }

    pub(crate) fn move_gesture_with(
        &mut self,
        point: POINT,
        link_for: impl FnOnce(PaneId) -> Option<PaneLink>,
    ) -> Result<()> {
        if let Some((pane, input)) = self.move_gesture(point)
            && let Some(link) = link_for(pane)
        {
            link.send(input)?;
        }
        Ok(())
    }

    pub(crate) fn leave_pane(
        &mut self,
        link_for: impl FnOnce(PaneId) -> Option<PaneLink>,
    ) -> Result<()> {
        if let Some((pane, _)) = self.pane.take()
            && let Some(link) = link_for(pane)
        {
            link.send(DndInput::Leave)?;
        }
        Ok(())
    }

    pub(crate) fn end_drag(
        &mut self,
        link_for: impl FnOnce(PaneId) -> Option<PaneLink>,
    ) -> Result<()> {
        self.protocol_panes.clear();
        self.leave_pane(link_for)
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

    pub(crate) fn forget_pane(&mut self, pane: PaneId) {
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
