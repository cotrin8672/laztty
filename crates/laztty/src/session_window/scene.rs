use super::AttachedWindow;
use crate::{
    host::compose::{PaintCursor, Viewport, color_frame_selection, compose_viewport},
    session_frame::{
        CELL_CACHE_BYTES, DecodedCells, MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES, validate_progress,
    },
    session_wire::{ScrollAck, Snapshot},
    status_line::TabLabel,
};
use anyhow::{Result, ensure};
use laztty_core::Frame;
use laztty_session::{PanePlacement, PaneRect};
use std::collections::{HashMap, HashSet};

pub(super) struct Scene {
    pub revision: u64,
    pub layout_revision: u64,
    pub scroll_ack: Option<ScrollAck>,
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
    decoded_cells: Option<DecodedCells>,
    pub history_rows: u32,
    pub screen_revision: Option<u64>,
}

impl Scene {
    pub fn decode(snapshot: Snapshot, previous: Option<&mut Self>) -> Result<Self> {
        let Snapshot {
            revision,
            layout_revision,
            grid,
            active,
            tab,
            tabs,
            panes,
            labels,
            scroll_ack,
            ..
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
        ensure!(
            panes
                .iter()
                .try_fold(0usize, |total, pane| total
                    .checked_add(pane.frame.image_byte_count()))
                .is_some_and(|bytes| bytes <= laztty_core::MAX_FRAME_IMAGE_BYTES),
            "session frame exceeds the image limit"
        );
        let labels = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                validate_progress(label.progress)?;
                Ok(TabLabel {
                    index,
                    active: index == tab,
                    directory: label.directory,
                    program: label.program,
                    program_status: label.program_status,
                    progress: label.progress,
                    ssh_host: label.ssh_host,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut ids = HashSet::with_capacity(panes.len());
        // A layout change may still need the old frames for the split animation.
        let mut previous =
            previous.filter(|scene| scene.layout_revision == layout_revision && scene.tab == tab);
        let mut reused = Vec::new();
        let mut remaining_cache = CELL_CACHE_BYTES;
        let mut panes = panes
            .into_iter()
            .enumerate()
            .map(|(index, pane)| {
                let [x, y, w, h] = pane.rect;
                ensure!(ids.insert(pane.id), "duplicate pane in the session layout");
                ensure!(
                    x.checked_add(w).is_some_and(|end| end <= grid.0)
                        && y.checked_add(h).is_some_and(|end| end <= grid.1),
                    "pane extends beyond the session grid"
                );
                let cached = previous
                    .as_ref()
                    .and_then(|scene| scene.panes.get(index))
                    .filter(|prior| prior.placement.id == pane.id)
                    .and_then(|prior| Some((&prior.frame, prior.decoded_cells.as_ref()?)));
                let (frame, decoded_cells, reused_cells) =
                    pane.frame.decode(cached, &mut remaining_cache)?;
                if reused_cells {
                    reused.push(index);
                }
                Ok(Pane {
                    placement: PanePlacement {
                        id: pane.id,
                        rect: PaneRect { x, y, w, h },
                    },
                    frame,
                    decoded_cells,
                    history_rows: pane.history_rows,
                    screen_revision: pane.screen_revision,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            ids.contains(&active),
            "the session's active pane is absent from its visible grid"
        );
        // Move buffers only after the entire snapshot has passed validation.
        if let Some(previous) = previous.take() {
            for index in reused {
                let prior = &mut previous.panes[index].frame;
                let frame = &mut panes[index].frame;
                frame.cells = std::mem::take(&mut prior.cells);
                if let Some((row, old_row)) = frame.preceding.as_mut().zip(prior.preceding.as_mut())
                {
                    row.cells = std::mem::take(&mut old_row.cells);
                }
            }
        }
        Ok(Self {
            revision,
            layout_revision,
            scroll_ack,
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

    pub fn ssh_host(&self) -> Option<&str> {
        self.labels[self.tab].ssh_host.as_deref()
    }

    pub fn active_frame(&self) -> &Frame {
        &self.pane(self.active).expect("validated active pane").frame
    }
}

impl AttachedWindow {
    pub(super) fn update_split(&mut self, next: &Scene) {
        if self
            .scene
            .as_ref()
            .is_none_or(|previous| next.layout_revision == previous.layout_revision)
        {
            return;
        }
        self.pointer.layout_changed();
        self.cancel_dnd_gesture();
        let previous = self.scene.as_ref().unwrap();
        let body = self.body_grid();
        let cell = self.renderer.cell_size();
        let after = next.panes.iter().map(|p| p.placement).collect::<Vec<_>>();
        if self
            .split_transition
            .as_ref()
            .is_some_and(|motion| motion.matches(&after, body, cell))
        {
            return;
        }
        self.split_transition = None;
        if self.animations_enabled
            && self.displayed_layout == Some(previous.layout_revision)
            && next.tab == previous.tab
            && next.grid == previous.grid
        {
            let before = previous
                .panes
                .iter()
                .map(|p| p.placement)
                .collect::<Vec<_>>();
            self.split_transition = super::SplitTransition::new(
                &before,
                after,
                body,
                cell,
                self.presented_split.as_ref(),
                self.renderer.card_inset() != 0,
                |id| {
                    let mut frame = previous.pane(id)?.frame.clone();
                    color_frame_selection(&mut frame, &self.options.palette);
                    Some(frame)
                },
            );
            if let Some(transition) = &self.split_transition {
                self.presented_split = transition.sample(std::time::Instant::now());
            }
        }
    }

    pub(super) fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            self.cancel_wheel();
            self.chrome.reset();
            self.blink.stop();
            self.renderer.reset_cursor_animation();
            self.split_transition = None;
            self.presented_split = None;
            return Ok(());
        }
        self.refresh_title();
        let Some(scene) = &self.scene else {
            return Ok(());
        };
        let split = self
            .split_transition
            .as_ref()
            .and_then(|motion| motion.sample(std::time::Instant::now()));
        let panes = scene
            .panes
            .iter()
            .map(|pane| {
                let placement = pane.placement;
                let mut frame = if let Some(saved) = split
                    .as_ref()
                    .and_then(|motion| motion.source_frame(placement.id))
                {
                    saved.clone()
                } else {
                    let mut frame = pane.frame.clone();
                    color_frame_selection(&mut frame, &self.options.palette);
                    frame
                };
                if scene.active == placement.id
                    && self
                        .keys
                        .composition_pane
                        .is_none_or(|id| id == placement.id)
                    && let Some(preedit) = &self.keys.preedit
                {
                    preedit.paint(&mut frame, self.options.palette.compose_cursor);
                }
                (placement, frame)
            })
            .collect();
        // Before composing: the title bar offset moves every pane layer together.
        let foreground = self
            .options
            .palette
            .foreground
            .or_else(|| {
                scene
                    .panes
                    .iter()
                    .find(|pane| pane.placement.id == scene.active)
                    .or_else(|| scene.panes.first())
                    .map(|pane| pane.frame.default_fg)
            })
            .unwrap_or(laztty_core::Rgb {
                r: 230,
                g: 232,
                b: 235,
            });
        let chrome_frame = crate::chrome::ChromeFrame {
            tabs: &scene.labels,
            options: self.options.status_line,
            foreground,
            dpi: self.size.2,
            maximized: self.window.is_maximized(),
            title_bar: !self.window.is_decorated() && self.window.fullscreen().is_none(),
            animate: self.animations_enabled,
        };
        self.chrome.paint(
            &mut self.renderer,
            (self.size.0, self.size.1),
            chrome_frame,
            std::time::Instant::now(),
        );
        let mut scroll_offsets = HashMap::new();
        let composite = compose_viewport(
            Viewport {
                cards: self.renderer.card_inset() != 0,
                body: self.body_grid(),
                cell_size: self.renderer.cell_size(),
                grid: scene.grid,
                active: scene.active,
                split_color: self.options.palette.split,
            },
            panes,
            split.as_ref(),
            |_| true,
            |pane, _, pixels| {
                if pixels != 0 {
                    scroll_offsets.insert(pane, pixels);
                }
            },
        );
        // The footer spans the whole window, independent of the sidebar and PTY.
        let footer_cols = self.renderer.footer_columns();
        if let Some(status) = self.renderer.status_cells() {
            self.status.update_snapshot(
                status,
                scene.active_frame(),
                "NORMAL",
                footer_cols,
                &scene.labels,
            );
        }
        let leader = self.focused
            && self.options.palette.compose_cursor.is_some()
            && self.shortcut.leader_is_active(std::time::Instant::now());
        let presented = composite.paint(
            &mut self.renderer,
            &self.window,
            &mut self.blink,
            PaintCursor {
                animate: self.animations_enabled && self.split_transition.is_none(),
                copy_mode: false,
                pin_copy_cursor: false,
                frame_interval: self.frame_interval,
                focused: self.focused,
                composing: self.keys.preedit.is_some() || leader,
                blink_rate: self.options.blink_rate,
                compose_color: self.options.palette.compose_cursor,
                cursor_color: self.cursor_color,
            },
        )?;
        super::SplitTransition::after_paint(
            &mut self.split_transition,
            &mut self.presented_split,
            split,
            std::time::Instant::now(),
            self.frame_interval,
            presented,
        );
        if presented {
            let scroll_ack = scene.scroll_ack;
            self.displayed_layout = Some(scene.layout_revision);
            self.pointer.present_history(&scene.panes, &scroll_offsets);
            self.retrying_present = false;
            self.wheel_presented(scroll_ack, std::time::Instant::now());
        } else if !self.retrying_present {
            self.retrying_present = true;
            self.window.request_redraw();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
