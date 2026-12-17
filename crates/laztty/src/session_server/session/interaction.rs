use super::{DndEvent, Input, Live, Reply, input, shell_paste_text};
use anyhow::{Context, Result, ensure};
use laztty_core::{DndInput, KittyDropStatus};
use laztty_session::{PaneId, TabId};
use std::path::PathBuf;

impl Live {
    pub(super) fn copy_output(
        &self,
        tab: TabId,
        pane: PaneId,
        col: u16,
        row: i32,
        scroll_offset: u32,
        screen_revision: u64,
    ) -> Result<Reply> {
        ensure!(
            self.mux.visible_rect_in(tab, pane).is_some(),
            "pane is not visible"
        );
        let output = self.mux.terminal(pane).and_then(|terminal| {
            terminal.command_output_from_frame(col, row, scroll_offset, screen_revision)
        });
        Ok(output.map_or(Reply::Ok, Reply::CopiedOutput))
    }

    pub(super) fn paste_clipboard(&mut self, id: u64, pane: PaneId) -> Result<()> {
        if let Some(terminal) = self.mux.terminal(pane)
            && self.clipboard.paste(id, pane, terminal)?
        {
            self.views
                .get_mut(&id)
                .context("attachment has ended")?
                .changed();
        }
        Ok(())
    }

    pub(super) fn route_input(
        &mut self,
        id: u64,
        selected: PaneId,
        pane: PaneId,
        follow_selection: bool,
        input: Input,
    ) -> Result<(Reply, bool)> {
        // Requests from one window apply in order, so the view's
        // selection already includes the sender's earlier tab and pane
        // changes. Pointer input stays at the pane it was aimed at.
        let pane = if follow_selection && !matches!(input, Input::Mouse { .. }) {
            selected
        } else {
            pane
        };
        self.apply_input(id, pane, input)
    }

    pub(super) fn drop_input(
        &mut self,
        id: u64,
        tab: TabId,
        pane: PaneId,
        input: DndInput,
        fallback_paths: &[PathBuf],
    ) -> Result<()> {
        // Pointer requests start transfers and need the pane on screen.
        // Replies of a running transfer follow it across tab changes.
        // A pane that ended or left the screen declines without a notice.
        let pointer = matches!(
            input,
            DndInput::Hover { .. } | DndInput::Drop { .. } | DndInput::Gesture { .. }
        );
        let terminal = self
            .mux
            .terminal(pane)
            .filter(|_| !pointer || self.mux.visible_rect_in(tab, pane).is_some());
        let failure = match input {
            DndInput::Hover { hover, .. } => Some(DndEvent::DropStatus {
                hover,
                status: KittyDropStatus::Reject,
            }),
            DndInput::Drop { transfer, .. } => Some(DndEvent::DropRejected { transfer }),
            _ => None,
        };
        let is_file_drop =
            matches!(input, DndInput::Drop { operations, .. } if operations & 1 != 0);
        match terminal.and_then(|terminal| Some((terminal, terminal.kitty_dnd(id, input).ok()?))) {
            Some((terminal, KittyDropStatus::Disabled))
                if is_file_drop && !fallback_paths.is_empty() =>
            {
                let program = if terminal.modes().alternate_screen {
                    None
                } else {
                    self.mux.program(pane)
                };
                let text = shell_paste_text(fallback_paths, program);
                terminal.clear_selection();
                terminal.paste(&text)?;
            }
            None => {
                if let Some(failure) = failure {
                    self.dnd.push(id, pane, failure);
                    if let Some(view) = self.views.get(&id) {
                        view.wake.notify();
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn apply_input(
        &mut self,
        id: u64,
        pane: PaneId,
        input: Input,
    ) -> Result<(Reply, bool)> {
        // Resolve after all earlier mouse requests, even when the window
        // has not yet received a frame with the updated selection.
        if matches!(&input, Input::Physical { event, .. }
                    if event.legacy_interrupt && event.action == laztty_core::KeyAction::Press)
            && let Some(text) = self
                .mux
                .terminal(pane)
                .and_then(|t| t.attachment_selection(id))
        {
            return Ok((Reply::CopiedOutput(text), false));
        }
        if input::handle(
            &self.mux,
            &mut self.views,
            id,
            pane,
            input,
            self.geometry.cell_px,
        )? {
            self.views
                .get_mut(&id)
                .context("attachment has ended")?
                .changed();
        }
        Ok((Reply::Ok, false))
    }
}
