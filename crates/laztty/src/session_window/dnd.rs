use super::AttachedWindow;
use crate::{
    dnd::{
        DndHub, PaneLink,
        incoming::{self, DropData, DropOffer},
        outgoing::DragPlan,
    },
    host::dropped_files::{DropHost, shell_paste_text},
    session_wire::Input,
};
use anyhow::Result;
use laztty_core::{DndInput, KittyDropPosition, KittyDropStatus};
use std::{path::PathBuf, sync::Arc};
use windows_sys::Win32::Foundation::POINT;

impl AttachedWindow {
    fn dnd_link(&self, pane: u64) -> Option<PaneLink> {
        self.kitty_dnd_enabled.then(|| PaneLink::Session {
            pane,
            sender: self.client.dnd_sender(),
        })
    }

    pub(super) fn handle_dnd_events(&mut self) {
        for (pane, event) in self.dnd.take_ui() {
            if let Some(link) = self.dnd_link(pane) {
                self.file_drag.handle_event(&self.dnd, pane, link, event);
            }
        }
    }

    pub(crate) fn take_drag(&mut self) -> Option<(DragPlan, Arc<DndHub>)> {
        self.file_drag
            .take_drag()
            .map(|plan| (plan, self.dnd.clone()))
    }

    pub(crate) fn close_dnd(&self) {
        self.dnd.close();
    }

    pub(super) fn press_dnd_gesture(
        &mut self,
        point: POINT,
        pane: u64,
        position: KittyDropPosition,
    ) {
        self.cancel_dnd_gesture();
        if self.kitty_dnd_enabled {
            self.file_drag.press(point, pane, position);
        }
    }

    pub(super) fn move_dnd_gesture(&mut self, point: POINT) {
        if let Some((pane, input)) = self.file_drag.move_gesture(point)
            && let Some(link) = self.dnd_link(pane)
        {
            let _ = link.send(input);
        }
    }

    pub(super) fn cancel_dnd_gesture(&mut self) {
        if let Some((pane, input)) = self.file_drag.cancel_gesture()
            && let Some(link) = self.dnd_link(pane)
        {
            let _ = link.send(input);
        }
    }

    fn leave_dnd_pane(&mut self) -> Result<()> {
        if let Some((pane, _)) = self.file_drag.pane.take()
            && let Some(link) = self.dnd_link(pane)
        {
            link.send(DndInput::Leave)?;
        }
        Ok(())
    }

    pub(super) fn legacy_file_drop(&mut self, point: POINT, paths: Vec<PathBuf>) -> Result<()> {
        DropHost::drop_at(
            self,
            point,
            DropOffer::FILES,
            1,
            DropData {
                paths,
                ..Default::default()
            },
        )?;
        Ok(())
    }

    fn handle_drop(
        &mut self,
        point: POINT,
        offer: DropOffer,
        ops: u8,
        data: DropData,
    ) -> Result<u8> {
        let Some((pane, position)) = self.drop_position(point) else {
            return Ok(0);
        };
        if data.is_empty() {
            return Ok(0);
        }
        let Some(link) = self.dnd_link(pane) else {
            if data.paths.is_empty() || ops & 1 == 0 {
                return Ok(0);
            }
            let text = shell_paste_text(
                &data.paths,
                self.options.command.first().map(String::as_str),
            );
            self.input_at(pane, Input::Paste(text));
            return Ok(1);
        };
        let status = match self.file_drag.pane {
            Some((current, hover)) if pane == current => self.dnd.status(pane, hover),
            _ => None,
        };
        let protocol = self.file_drag.protocol_panes.contains(&pane);
        let fallback = if ops & 1 != 0
            && !protocol
            && status.unwrap_or(KittyDropStatus::Disabled) == KittyDropStatus::Disabled
        {
            data.paths.clone()
        } else {
            Vec::new()
        };
        let operation = match status {
            Some(status) if status != KittyDropStatus::Disabled => status.operation() & ops,
            _ => u8::from(!fallback.is_empty()),
        };
        let mimes = offer.mimes();
        let transfer = self.file_drag.next_id();
        incoming::serve(
            &self.dnd,
            pane,
            transfer,
            link,
            mimes.clone(),
            data,
            self.dnd.dragging(),
        );
        let input = DndInput::Drop {
            transfer,
            position,
            mimes,
            operations: ops,
            machine: crate::dnd::machine_id().into(),
        };
        if let Err(error) = self.client.dnd_sender().drop(pane, input, fallback) {
            self.dnd.stop_reader(pane, transfer);
            return Err(error);
        }
        Ok(operation)
    }
}

impl DropHost for AttachedWindow {
    fn drag_over(&mut self, point: Option<POINT>, offer: DropOffer, ops: u8) -> Result<u8> {
        let destination = point.and_then(|point| self.drop_position(point));
        if self.file_drag.pane.map(|(pane, _)| pane) != destination.map(|(pane, _)| pane) {
            self.leave_dnd_pane()?;
        }
        let Some((pane, position)) = destination else {
            return Ok(0);
        };
        let fallback =
            u8::from(offer.files && ops & 1 != 0 && !self.file_drag.protocol_panes.contains(&pane));
        let Some(link) = self.dnd_link(pane) else {
            return Ok(fallback);
        };
        let hover = self
            .file_drag
            .pane
            .map(|(_, id)| id)
            .unwrap_or_else(|| self.file_drag.next_id());
        self.file_drag.pane = Some((pane, hover));
        link.send(DndInput::Hover {
            hover,
            position,
            mimes: offer.mimes(),
            operations: ops,
        })?;
        Ok(match self.dnd.status(pane, hover) {
            Some(KittyDropStatus::Disabled) => fallback,
            None => 0,
            Some(status) => {
                self.file_drag.protocol_panes.insert(pane);
                status.operation() & ops
            }
        })
    }

    fn drag_end(&mut self) -> Result<()> {
        self.file_drag.protocol_panes.clear();
        self.leave_dnd_pane()
    }

    fn drop_at(&mut self, point: POINT, offer: DropOffer, ops: u8, data: DropData) -> Result<u8> {
        self.cancel_wheel();
        let dropped = self.handle_drop(point, offer, ops, data);
        let end = self.drag_end();
        let operation = dropped?;
        end?;
        Ok(operation)
    }
}
