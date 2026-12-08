use super::AttachedWindow;
use crate::{
    host::compose::{PaintCursor, Viewport, color_frame_selection, compose_viewport},
    session_frame::{MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES},
    session_wire::Snapshot,
    status_line::TabLabel,
};
use anyhow::{Result, ensure};
use laztty_core::Frame;
use laztty_session::{PanePlacement, PaneRect};
use std::collections::HashSet;

pub(super) struct Scene {
    pub revision: u64,
    pub layout_revision: u64,
    pub grid: (u16, u16),
    pub active: u64,
    pub tab: usize,
    pub tabs: usize,
    pub panes: Vec<Pane>,
    labels: Vec<TabLabel>,
}

pub(super) struct Pane {
    pub placement: PanePlacement,
    pub frame: Frame,
}

impl Scene {
    pub fn decode(snapshot: Snapshot) -> Result<Self> {
        let Snapshot {
            revision,
            layout_revision,
            grid,
            active,
            tab,
            tabs,
            panes,
            labels,
        } = snapshot;
        ensure!(
            grid.0 >= 2
                && grid.1 >= 1
                && usize::from(grid.0) * usize::from(grid.1) <= MAX_FRAME_CELLS,
            "invalid session grid"
        );
        ensure!(
            tab < tabs && labels.len() == tabs,
            "invalid session tab list"
        );
        ensure!(
            panes
                .iter()
                .try_fold(0usize, |cells, pane| cells
                    .checked_add(pane.frame.cell_count()))
                .is_some_and(|cells| cells <= MAX_FRAME_CELLS),
            "session frame exceeds the cell limit"
        );
        ensure!(
            panes
                .iter()
                .try_fold(0usize, |total, pane| total
                    .checked_add(pane.frame.text_byte_count()))
                .is_some_and(|text| text <= MAX_FRAME_TEXT_BYTES),
            "session frame exceeds the text limit"
        );
        let labels = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| TabLabel {
                index,
                active: index == tab,
                directory: label.directory,
                program: label.program,
                program_status: label.program_status,
            })
            .collect();
        let mut ids = HashSet::with_capacity(panes.len());
        let panes = panes
            .into_iter()
            .map(|pane| {
                let [x, y, w, h] = pane.rect;
                ensure!(ids.insert(pane.id), "duplicate pane in the session layout");
                ensure!(
                    x.checked_add(w).is_some_and(|end| end <= grid.0)
                        && y.checked_add(h).is_some_and(|end| end <= grid.1),
                    "pane extends beyond the session grid"
                );
                Ok(Pane {
                    placement: PanePlacement {
                        id: pane.id,
                        rect: PaneRect { x, y, w, h },
                    },
                    frame: pane.frame.into_frame()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            ids.contains(&active),
            "the session's active pane is absent from its visible grid"
        );
        Ok(Self {
            revision,
            layout_revision,
            grid,
            active,
            tab,
            tabs,
            panes,
            labels,
        })
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.placement.id == id)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.pane(id).is_some()
    }

    pub fn program_status(&self) -> Option<&str> {
        self.labels[self.tab].program_status.as_deref()
    }

    pub fn active_frame(&self) -> &Frame {
        &self.pane(self.active).expect("validated active pane").frame
    }
}

impl AttachedWindow {
    pub(super) fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            self.blink.stop();
            return Ok(());
        }
        self.refresh_title();
        let Some(scene) = &self.scene else {
            return Ok(());
        };
        let panes = scene
            .panes
            .iter()
            .map(|pane| {
                let placement = pane.placement;
                let mut frame = pane.frame.clone();
                color_frame_selection(&mut frame, &self.options.palette);
                if scene.active == placement.id
                    && self
                        .keys
                        .composition_pane
                        .is_none_or(|id| id == placement.id)
                    && let Some(preedit) = &self.keys.preedit
                {
                    let color = self
                        .options
                        .palette
                        .compose_cursor
                        .unwrap_or(frame.cursor_bg);
                    frame.show_preedit_clause(
                        &preedit.text,
                        preedit.caret,
                        preedit.target.clone(),
                        color,
                    );
                }
                (placement, frame)
            })
            .collect();
        let composite = compose_viewport(
            &self.renderer,
            Viewport {
                client: (self.size.0, self.size.1),
                grid: scene.grid,
                active: scene.active,
                split_color: self.options.palette.split,
            },
            panes,
            |_| true,
            |_, _, _| {},
        );
        if let Some(status) = self.renderer.status_cells() {
            self.status.update_snapshot(
                status,
                scene.active_frame(),
                "NORMAL",
                scene.grid.0,
                &scene.labels,
            );
        }
        if composite.paint(
            &mut self.renderer,
            &self.window,
            &mut self.blink,
            PaintCursor {
                focused: self.focused,
                composing: self.keys.preedit.is_some(),
                blink_rate: self.options.blink_rate,
                compose_color: self.options.palette.compose_cursor,
            },
        )? {
            self.displayed_layout = Some(scene.layout_revision);
        } else {
            self.window.request_redraw();
        }
        Ok(())
    }
}
