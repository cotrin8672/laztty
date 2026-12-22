use super::AttachedWindow;
use crate::{
    dnd::{
        DndHub, PaneLink,
        incoming::{self, DropData, DropOffer},
        outgoing::DragPlan,
    },
    host::dropped_files::DropHost,
    session_wire::Input,
    terminal_input::shell_paste_text,
};
use anyhow::Result;
use laztty_terminal_api::{DndInput, KittyDropPosition, KittyDropStatus};
use std::sync::Arc;
use windows_sys::Win32::Foundation::POINT;

fn session_link(
    enabled: bool,
    client: &crate::session_client::WindowConnection,
    pane: u64,
) -> Option<PaneLink> {
    enabled.then(|| PaneLink {
        pane,
        sender: client.dnd_sender(),
    })
}

impl AttachedWindow {
    fn dnd_link(&self, pane: u64) -> Option<PaneLink> {
        session_link(self.kitty_dnd_enabled, &self.client, pane)
    }

    pub(super) fn handle_dnd_events(&mut self) {
        let (enabled, client) = (self.kitty_dnd_enabled, &self.client);
        self.file_drag
            .handle_hub_events(&self.dnd, |pane| session_link(enabled, client, pane));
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
        let (enabled, client) = (self.kitty_dnd_enabled, &self.client);
        let _ = self
            .file_drag
            .move_gesture_with(point, |pane| session_link(enabled, client, pane));
    }

    pub(super) fn cancel_dnd_gesture(&mut self) {
        let (enabled, client) = (self.kitty_dnd_enabled, &self.client);
        self.file_drag
            .cancel_gesture_with(|pane| session_link(enabled, client, pane));
    }

    fn leave_dnd_pane(&mut self) -> Result<()> {
        let (enabled, client) = (self.kitty_dnd_enabled, &self.client);
        self.file_drag
            .leave_pane(|pane| session_link(enabled, client, pane))
    }
}

impl DropHost for AttachedWindow {
    fn handle_drop(
        &mut self,
        point: POINT,
        offer: DropOffer,
        ops: u8,
        data: DropData,
    ) -> Result<u8> {
        self.cancel_wheel();
        if let Some(palette) = self.modal.palette_mut() {
            if ops & 1 == 0 || data.paths.is_empty() {
                return Ok(0);
            }
            let text = data
                .paths
                .iter()
                .filter_map(|path| path.to_str())
                .collect::<Vec<_>>()
                .join(" ");
            palette.type_text(&text);
            self.window.request_redraw();
            return Ok(1);
        }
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

    fn drag_over(&mut self, point: Option<POINT>, offer: DropOffer, ops: u8) -> Result<u8> {
        if self.modal.has_palette() {
            self.leave_dnd_pane()?;
            return Ok(u8::from(point.is_some() && offer.files && ops & 1 != 0));
        }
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
        let (hover, input) = self.file_drag.hover(pane, position, offer, ops);
        link.send(input)?;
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
        let (enabled, client) = (self.kitty_dnd_enabled, &self.client);
        self.file_drag
            .end_drag(|pane| session_link(enabled, client, pane))
    }
}

#[cfg(test)]
impl AttachedWindow {
    fn fixture_contains(&self, pane: u64, marker: &str) -> bool {
        self.scene
            .as_ref()
            .and_then(|scene| scene.pane(pane))
            .is_some_and(|p| {
                p.frame
                    .cells
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<String>()
                    .contains(marker)
            })
    }

    pub(crate) fn drop_fixture_ready(&mut self, panes: [u64; 2]) -> Result<bool> {
        self.animations_enabled = false;
        self.split_transition = None;
        self.update_from_server()?;
        // A cold DX12 paint can consume the entire PTY wait on a software adapter.
        if !panes
            .into_iter()
            .all(|id| self.fixture_contains(id, "DND-READY"))
        {
            return Ok(false);
        }
        self.paint()?;
        Ok(self.layout_displayed())
    }

    pub(crate) fn drop_fixture_point(&self, pane: u64) -> POINT {
        let cell = self.visual.renderer.cell_size();
        let rect = self
            .scene
            .as_ref()
            .unwrap()
            .pane(pane)
            .unwrap()
            .placement
            .rect;
        let grid = self.body_grid().at_cell((rect.x, rect.y), cell);
        POINT {
            x: grid.origin.0 + 2 * cell.0 as i32,
            y: grid.origin.1 + cell.1 as i32,
        }
    }

    pub(crate) fn cancel_drop_fixture(&mut self, pane: u64) -> Result<bool> {
        self.update_from_server()?;
        Ok(self.fixture_contains(pane, "DND-CANCELLED"))
    }
    pub(crate) fn write_drop_fixture(&mut self, pane: u64) {
        self.input_at(pane, Input::Text("!".into()));
    }
}
