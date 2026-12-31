use super::{AttachedWindow, pointer::PaneClick};
use crate::{
    host::compose::{PaintCursor, Viewport, color_frame_selection, compose_viewport},
    session_frame::{
        CELL_CACHE_BYTES, DecodedCells, MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES, validate_progress,
    },
    session_wire::{DormantState, Input, ScrollAck, Snapshot},
    status_line::TabLabel,
};
use anyhow::{Result, ensure};
use laztty_session::{PanePlacement, PaneRect};
use laztty_terminal_api::{Cell, Frame, Rgb};
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
};

// Panes without a PTY use the same built-in colors as a terminal without a config.
const WAITING_FG: Rgb = laztty_terminal_api::default_colors::FOREGROUND;
const WAITING_BG: Rgb = laztty_terminal_api::default_colors::BACKGROUND;

pub(super) struct Scene {
    pub revision: u64,
    pub layout_revision: u64,
    pub scroll_ack: Option<ScrollAck>,
    pub grid: (u16, u16),
    pub active: u64,
    pub tab: usize,
    pub tabs: usize,
    pub panes: Vec<Pane>,
    pub surfaces: Vec<crate::session_wire::Surface>,
    dormant: Vec<(PanePlacement, DormantState)>,
    waiting: OnceCell<Vec<(PanePlacement, Frame)>>,
    labels: Vec<TabLabel>,
}

pub(super) struct Pane {
    pub placement: PanePlacement,
    pub frame: Frame,
    decoded_cells: Option<DecodedCells>,
    selected: OnceCell<SelectedCells>,
    pub history_rows: u32,
    pub screen_revision: Option<u64>,
}

struct SelectedCells {
    colors: (Option<Rgb>, Option<Rgb>),
    cells: std::sync::Arc<Vec<Cell>>,
    preceding: Option<laztty_terminal_api::PrecedingRow>,
}

impl Pane {
    // A pane belongs to one decoded snapshot. Never put selection colors
    // in its original cells: they may be reused to decode the next snapshot.
    fn paint_frame(&self, palette: &crate::config::Palette) -> Frame {
        let mut frame = self.frame.clone();
        if frame.selection.is_empty() || frame.cells.len() > CELL_CACHE_BYTES / size_of::<Cell>() {
            color_frame_selection(&mut frame, palette);
            return frame;
        }
        let colors = (palette.selection_fg, palette.selection_bg);
        if let Some(selected) = self.selected.get() {
            if selected.colors == colors {
                frame.cells = selected.cells.clone();
                frame.preceding = selected.preceding.clone();
                return frame;
            }
            // A live palette reload can precede the next snapshot.
            color_frame_selection(&mut frame, palette);
            return frame;
        }
        color_frame_selection(&mut frame, palette);
        let _ = self.selected.set(SelectedCells {
            colors,
            cells: frame.cells.clone(),
            preceding: frame.preceding.clone(),
        });
        frame
    }
}

impl Scene {
    pub fn decode(snapshot: Snapshot, previous: Option<&mut Self>) -> Result<Self> {
        let Snapshot {
            surfaces,
            revision,
            layout_revision,
            grid,
            active,
            tab,
            tabs,
            panes,
            dormant,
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
            crate::session_wire::fits_cell_limit(&panes, &dormant),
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
                .is_some_and(|bytes| bytes <= laztty_terminal_api::MAX_FRAME_IMAGE_BYTES),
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
                    id: label.id,
                    title: label.title,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut ids = HashSet::with_capacity(panes.len() + dormant.len());
        let mut placement = |id, [x, y, w, h]: [u16; 4]| -> Result<PanePlacement> {
            ensure!(ids.insert(id), "duplicate pane in the session layout");
            ensure!(
                x.checked_add(w).is_some_and(|end| end <= grid.0)
                    && y.checked_add(h).is_some_and(|end| end <= grid.1),
                "pane extends beyond the session grid"
            );
            Ok(PanePlacement {
                id,
                rect: PaneRect { x, y, w, h },
            })
        };
        let dormant = dormant
            .into_iter()
            .map(|pane| Ok((placement(pane.id, pane.rect)?, pane.state)))
            .collect::<Result<Vec<_>>>()?;
        // A layout change may still need the old frames for the split animation.
        let mut previous =
            previous.filter(|scene| scene.layout_revision == layout_revision && scene.tab == tab);
        let mut reused = Vec::new();
        let mut remaining_cache = CELL_CACHE_BYTES;
        let mut panes = panes
            .into_iter()
            .enumerate()
            .map(|(index, pane)| {
                let placement = placement(pane.id, pane.rect)?;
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
                    placement,
                    frame,
                    decoded_cells,
                    selected: OnceCell::new(),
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
        let mut waiting = OnceCell::new();
        if let Some(previous) = previous.take() {
            if dormant == previous.dormant {
                waiting = std::mem::take(&mut previous.waiting);
            }
            for index in reused {
                let prior = &mut previous.panes[index].frame;
                let frame = &mut panes[index].frame;
                frame.cells =
                    std::mem::replace(&mut prior.cells, laztty_terminal_api::Frame::empty_cells());
                if let Some((row, old_row)) = frame.preceding.as_mut().zip(prior.preceding.as_mut())
                {
                    row.cells = std::mem::take(&mut old_row.cells);
                }
            }
        }
        Ok(Self {
            surfaces,
            revision,
            layout_revision,
            scroll_ack,
            grid,
            active,
            tab,
            tabs,
            panes,
            dormant,
            waiting,
            labels,
        })
    }

    pub(super) fn script_view(
        &self,
        session_name: Option<&str>,
        focused: bool,
    ) -> crate::config::ScriptView {
        let tabs = self
            .labels
            .iter()
            .map(|label| crate::config::ScriptTab {
                id: label.id.unwrap_or(label.index as u64),
                index: label.index,
                active: label.active,
                title: label
                    .title
                    .clone()
                    .unwrap_or_else(|| label.directory.clone()),
                cwd: label.directory.clone(),
                program: label.program.clone(),
                ssh_host: label.ssh_host.clone(),
                status: label.program_status.clone(),
                progress: label
                    .progress
                    .map(|progress| crate::config::ScriptProgress {
                        state: match progress.state {
                            laztty_terminal_api::ProgressState::Normal => "normal",
                            laztty_terminal_api::ProgressState::Error => "error",
                            laztty_terminal_api::ProgressState::Indeterminate => "indeterminate",
                            laztty_terminal_api::ProgressState::Paused => "paused",
                        },
                        percent: progress.percent,
                    }),
            })
            .collect();
        let active_label = self.labels.get(self.tab);
        let active_frame = self.active_frame();
        let active_pane = active_label.map(|label| crate::config::ScriptPane {
            id: self.active,
            title: active_frame
                .map(|frame| frame.title.clone())
                .or_else(|| label.title.clone())
                .unwrap_or_default(),
            cwd: active_frame
                .and_then(|frame| frame.directory.as_ref().map(|path| path.to_string()))
                .unwrap_or_else(|| label.directory.clone()),
            program: label.program.clone(),
            ssh_host: label.ssh_host.clone(),
            user_vars: active_frame
                .map(|frame| {
                    frame
                        .user_vars
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default(),
        });
        crate::config::ScriptView {
            session_name: session_name.unwrap_or("").to_owned(),
            active_tab: active_label.map(|_| self.tab),
            tabs,
            active_pane,
            focused,
            cols: self.grid.0,
            rows: self.grid.1,
        }
    }

    pub(super) fn labels(&self) -> &[TabLabel] {
        &self.labels
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.placement.id == id)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.pane(id).is_some()
    }

    pub fn is_dormant(&self, id: u64) -> bool {
        self.dormant.iter().any(|(pane, _)| pane.id == id)
    }

    pub fn reviewing(&self, pane: u64, layout: u64) -> bool {
        self.layout_revision == layout
            && self.active == pane
            && self.dormant.iter().any(|(placement, state)| {
                placement.id == pane
                    && placement.rect.w > 0
                    && placement.rect.h > 0
                    && *state == DormantState::ResumePending
            })
    }

    pub fn active_title(&self) -> &str {
        if let Some(frame) = self.active_frame() {
            return &frame.title;
        }
        self.dormant
            .iter()
            .find(|(pane, _)| pane.id == self.active)
            .map_or("Waiting", |(_, state)| marker(*state)[0])
    }

    pub fn dormant_at(
        &self,
        split: Option<&crate::host::split_motion::SplitFrame>,
        body: laztty_render::GridPlacement,
        cell: (u32, u32),
        point: (i32, i32),
        primary: bool,
    ) -> Option<PaneClick> {
        self.dormant.iter().find_map(|(placement, state)| {
            let pixels = crate::host::split_motion::PanePixels::live_terminal(
                split, *placement, body, cell,
            )?;
            if !pixels.contains(point) {
                return None;
            }
            let id = placement.id;
            match state {
                DormantState::ResumePending => primary.then_some(PaneClick::Inspect(id)),
                DormantState::PreparingShell => primary.then_some(PaneClick::CancelPreparation(id)),
                // FocusPane itself requests a local shell for these states.
                DormantState::Failed | DormantState::SshPlaceholder => {
                    primary.then_some(PaneClick::Focus(id))
                }
                DormantState::Waiting | DormantState::Starting => {
                    (id != self.active).then_some(PaneClick::Focus(id))
                }
            }
        })
    }

    pub fn suppress_press(&self, pane: u64, repeat: bool, selection_pending: bool) -> bool {
        !repeat && !selection_pending && self.is_dormant(pane)
    }

    pub fn routes_input(&self, pane: u64, follow_selection: bool, input: &Input) -> bool {
        // Focus is logical. A key pressed during a selection change can be
        // held by another terminal, so let the server route its repeat/release.
        follow_selection
            || !self.is_dormant(pane)
            || matches!(input, Input::Focus(_))
            || matches!(input, Input::Physical { event, .. } if event.action != laztty_terminal_api::KeyAction::Press)
    }

    fn chrome_foreground(&self, palette: &crate::config::Palette) -> Rgb {
        palette.foreground.unwrap_or_else(|| {
            self.active_frame()
                .map_or(WAITING_FG, |frame| frame.default_fg)
        })
    }

    pub(super) fn clear_waiting(&mut self) {
        self.waiting.take();
    }

    fn waiting_frames(&self, palette: &crate::config::Palette) -> &[(PanePlacement, Frame)] {
        self.waiting.get_or_init(|| {
            let fg = palette.foreground.unwrap_or(WAITING_FG);
            let bg = palette.background.unwrap_or(WAITING_BG);
            self.dormant
                .iter()
                .map(|&(p, state)| (p, waiting_frame(p.rect, state, fg, bg)))
                .collect()
        })
    }

    pub fn program_status(&self) -> Option<&str> {
        self.labels[self.tab].program_status.as_deref()
    }

    pub fn ssh_host(&self) -> Option<&str> {
        self.labels[self.tab].ssh_host.as_deref()
    }

    pub fn active_frame(&self) -> Option<&Frame> {
        self.pane(self.active).map(|pane| &pane.frame)
    }

    pub fn placements(&self) -> impl Iterator<Item = PanePlacement> + '_ {
        self.panes
            .iter()
            .map(|pane| pane.placement)
            .chain(self.dormant.iter().map(|&(placement, _)| placement))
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
        let cell = self.visual.renderer.cell_size();
        let after = next.placements().collect::<Vec<_>>();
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
            let before = previous.placements().collect::<Vec<_>>();
            self.split_transition = super::SplitTransition::new(
                &before,
                after,
                body,
                cell,
                self.presented_split.as_ref(),
                self.visual.renderer.card_inset() != 0,
                |id| Some(previous.pane(id)?.paint_frame(&self.options.palette)),
            );
            if let Some(transition) = &self.split_transition {
                self.presented_split = transition.sample(std::time::Instant::now());
            }
        }
    }

    pub(super) fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            self.blur_surface();
            self.hide_surfaces();
            self.cancel_program_prompt();
            self.cancel_wheel();
            self.hide_sidebar_ui();
            crate::window_state::reset_minimized_motion(
                &mut self.chrome,
                &mut self.blink,
                &mut self.split_transition,
                &mut self.presented_split,
                &mut self.visual.renderer,
            );
            return Ok(());
        }
        self.refresh_title();
        self.place_sidebar_ui();
        let Some(scene) = &self.scene else {
            return Ok(());
        };
        let split = self
            .split_transition
            .as_ref()
            .and_then(|motion| motion.sample(std::time::Instant::now()));
        let mut panes: Vec<_> = scene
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
                    pane.paint_frame(&self.options.palette)
                };
                self.paint_link(pane, &mut frame);
                (placement, frame)
            })
            .collect();
        // Paint the chrome layers and record the current title bar overlay.
        panes.extend_from_slice(scene.waiting_frames(&self.options.palette));
        self.draw_input_overlay(scene.active, &mut panes);
        let chrome_frame = crate::chrome::ChromeFrame {
            foreground: scene.chrome_foreground(&self.options.palette),
            dpi: self.size.2,
            maximized: self.window.is_maximized(),
            title_bar: crate::window_state::title_bar_enabled(&self.window),
            animate: self.animations_enabled,
        };
        self.chrome.paint(
            &mut self.visual.renderer,
            (self.size.0, self.size.1),
            chrome_frame,
            std::time::Instant::now(),
        );
        let mut scroll_offsets = HashMap::new();
        let body = self.body_grid();
        let mut composite = compose_viewport(
            &mut self.split_buffers,
            Viewport {
                cards: self.visual.renderer.card_inset() != 0,
                body,
                cell_size: self.visual.renderer.cell_size(),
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
        let mut targets = if self.show_surfaces() {
            self.surface_targets(scene, split.as_ref(), &scroll_offsets)
        } else {
            Vec::new()
        };
        self.visual.surfaces.stage(&mut targets);
        if let Some(message) = &self.config.error {
            composite.draw_error(message);
        }
        let leader = self.focused
            && self.options.palette.compose_cursor.is_some()
            && self
                .shortcut
                .borrow()
                .leader_is_active(std::time::Instant::now());
        let copying = self.copying();
        let presented = composite.paint(
            &mut self.visual.renderer,
            &self.window,
            &mut self.blink,
            PaintCursor {
                animate: self.animations_enabled && self.split_transition.is_none(),
                jump_trail: self.options.cursor_jump_trail,
                copy_mode: copying,
                pin_copy_cursor: false,
                frame_interval: self.frame_interval,
                focused: self.focused,
                composing: self.keys.preedit.is_some() || leader,
                blink_rate: self.options.blink_rate,
                compose_color: self.options.palette.compose_cursor,
                cursor_color: self.cursor_color,
            },
            &mut self.split_buffers,
        )?;
        super::SplitTransition::after_paint(
            &mut self.split_transition,
            &mut self.presented_split,
            split,
            std::time::Instant::now(),
            self.frame_interval,
            presented,
        );
        self.software_retry = None;
        if presented {
            self.retrying_present = false;
            if self.remote_paused() {
                // Only a fresh snapshot can release the input gate. Repainting
                // the retained scene must not send link queries or run actions.
                if !self.awaiting_snapshot() && !self.client.closed() {
                    self.displayed_layout = Some(scene.layout_revision);
                }
                return Ok(());
            }
            let scroll_ack = scene.scroll_ack;
            self.displayed_layout = Some(scene.layout_revision);
            self.pointer.present_history(&scene.panes, &scroll_offsets);
            self.present_surfaces(targets);
            // The cell under a stationary pointer can change when a new frame lands.
            self.update_link();
            self.wheel_presented(scroll_ack, std::time::Instant::now());
            self.present_program_prompt();
        } else {
            self.schedule_present_retry();
        }
        if !self.remote_paused() {
            self.run_script_pending(None);
        }
        Ok(())
    }

    fn schedule_present_retry(&mut self) {
        if self.visual.renderer.waiting_for_software_frame() {
            self.software_retry = Some(std::time::Instant::now() + self.frame_interval);
        } else if !self.retrying_present {
            self.retrying_present = true;
            self.window.request_redraw();
        }
    }
}

fn marker(state: DormantState) -> &'static [&'static str] {
    match state {
        DormantState::Waiting => &["Waiting"],
        DormantState::Starting => &["Starting"],
        DormantState::PreparingShell => &["Waiting for shell", "Click to cancel"],
        DormantState::ResumePending => &["Resume pending", "Click to review", "Or close this pane"],
        DormantState::Failed => &[
            "Failed to start shell",
            "Click to retry local shell",
            "Or close this pane",
        ],
        DormantState::SshPlaceholder => &[
            "SSH not restored",
            "Click for a local shell",
            "Or close this pane",
        ],
    }
}

// A display-only layer. It never enters the decoded terminal cache or terminal hit testing.
fn waiting_frame(rect: PaneRect, state: DormantState, fg: Rgb, bg: Rgb) -> Frame {
    let cols = usize::from(rect.w);
    let rows = usize::from(rect.h);
    let mut cells = vec![Cell::blank(fg, bg, true); cols * rows];
    let lines: &[&str] = match (state, cols, rows) {
        (DormantState::PreparingShell, 0..=3, _) => &["X"],
        (DormantState::PreparingShell, 4..=5, _) => &["Stop"],
        (DormantState::PreparingShell, 6..=14, 1) => &["Cancel"],
        (DormantState::PreparingShell, 6..=14, _) => &["Wait", "Cancel"],
        (DormantState::PreparingShell, 46.., 1) => {
            &["Waiting for shell (20s limit)  Click to cancel"]
        }
        (DormantState::PreparingShell, 34.., 1) => &["Waiting for shell  Click to cancel"],
        (DormantState::PreparingShell, _, 1) => &["Click to cancel"],
        (DormantState::PreparingShell, 15..=16, _) => &["Waiting", "Click to cancel"],
        (DormantState::PreparingShell, 29.., _) => {
            &["Waiting for shell (20s limit)", "Click to cancel"]
        }
        (DormantState::ResumePending, 0..=4, _) => &["?"],
        (DormantState::ResumePending, 5..=6, _) => &["Click"],
        (DormantState::ResumePending, 7..=13, _) => &["Pending", "Click"],
        (DormantState::ResumePending, _, 1) => &["Pending: click"],
        (DormantState::ResumePending, 14..=22, _) => &["Resume pending", "Click for info"],
        _ => marker(state),
    };
    let top = rows.saturating_sub(lines.len()).div_ceil(2);
    for (index, line) in lines.iter().take(rows).enumerate() {
        let row = (top + index) * cols;
        let start = row + cols.saturating_sub(line.len()) / 2;
        crate::cell_row::write_text(&mut cells[start..row + cols], line, |_| {});
    }
    Frame {
        cols: rect.w,
        rows: rect.h,
        cells: cells.into(),
        default_fg: fg,
        default_bg: bg,
        cursor_fg: bg,
        cursor_bg: fg,
        cursor_border: fg,
        cursor: None,
        extra_cursors: Vec::new(),
        input_position: None,
        selection: Vec::new(),
        preceding: None,
        title: String::new(),
        user_vars: Default::default(),
        directory: None,
        progress: None,
        scroll_offset: 0,
        scroll_fraction: 0.,
        modes: Default::default(),
        webviews: Vec::new(),
        images: Vec::new(),
        sized_text: Vec::new(),
        row_delta: None,
        next_image_frame: None,
    }
}

#[cfg(test)]
mod tests;
