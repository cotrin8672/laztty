use super::{Host, PaneId, spawn_terminal};
use crate::config::{LaunchTarget, Palette};
use anyhow::{Context, Result, ensure};
use laztty_core::Frame;
use laztty_session::{EndOutcome, EndReason, Multiplexer, PanePlacement, PaneProgram};
use winit::window::CursorIcon;

struct ClosingPane {
    layout: Vec<PanePlacement>,
    id: PaneId,
    frame: Frame,
}

impl ClosingPane {
    fn capture(session: &Multiplexer, removing: &[PaneId], palette: &Palette) -> Option<Self> {
        let layout = session.visible();
        if layout.len() < 2 {
            return None;
        }
        let mut departing = layout.iter().filter(|pane| removing.contains(&pane.id));
        let id = departing.next()?.id;
        if departing.next().is_some() {
            return None;
        }
        let mut frame = session.session(id)?.frame_with_overscan(true);
        super::compose::color_frame_selection(&mut frame, palette);
        Some(Self { layout, id, frame })
    }
}

impl Host {
    pub(super) fn check_split_layout(&mut self) {
        if let Some(transition) = &self.split_transition
            && !transition.matches(
                &self.session.visible(),
                self.body_grid((self.size.0, self.size.1)),
                self.renderer.cell_size(),
            )
        {
            self.split_transition = None;
            self.presented_split = None;
        }
    }

    fn prepare_pane_switch(&mut self) -> Result<()> {
        self.restore_terminal_focus();
        self.release_app_button();
        self.cancel_pointer();
        if let Some(search) = self.search.take() {
            self.session.end_search(search);
        }
        if self.copy_mode {
            self.session.copy_command(laztty_core::CopyCommand::Close);
        }
        self.session.focus(false)
    }

    fn finish_pane_switch(&mut self) -> Result<()> {
        self.search = None;
        self.search_deadline = None;
        self.image_deadline = None;
        self.copy_mode = false;
        self.copy_exit_key = None;
        self.clipboard_reads.cancel();
        self.keyboard.reset_composition();
        self.hover_cell = None;
        self.hover_pane = None;
        self.pressed_link = None;
        self.link_cursor = false;
        self.wheel_remainder = 0.;
        self.blink.stop();
        self.shortcuts.borrow_mut().leader_deadline = None;
        self.status_line = crate::status_line::StatusLine::new(
            self.session.active_program(),
            &self.session.active_directory(),
            self.options.status_line,
        );
        let rect = self.session.active_rect();
        self.cells = (rect.w.max(2), rect.h.max(1));
        self.session.focus(self.focused)?;
        self.window.set_cursor(CursorIcon::Text);
        self.update_socket_panes();
        self.place_webview((self.size.0, self.size.1));
        self.invalidate();
        Ok(())
    }

    pub(super) fn activate_pane(&mut self, id: PaneId) -> Result<()> {
        if id != self.session.active_id() && self.session.session(id).is_some() {
            self.prepare_pane_switch()?;
            self.session.activate(id);
            self.finish_pane_switch()?;
        }
        Ok(())
    }

    pub(super) fn activate_tab(&mut self, index: usize) -> Result<()> {
        if index < self.session.tab_count() && index != self.session.active_tab() {
            self.prepare_pane_switch()?;
            self.session.activate_tab(index);
            self.check_split_layout();
            self.finish_pane_switch()?;
        }
        Ok(())
    }

    pub(super) fn relayout_sessions(&mut self) -> Result<()> {
        self.renderer
            .show_status_line(self.options.show_status_line || self.session.tab_count() > 1);
        self.resize(true)
    }

    pub(super) fn open_session(
        &mut self,
        entry: Option<LaunchTarget<'_>>,
        direction: Option<crate::config::Direction>,
    ) -> Result<()> {
        let direction = direction.map(laztty_session::Direction::from);
        let cells = if let Some(direction) = direction {
            let Some(size) = self.session.split_size(direction) else {
                return Ok(());
            };
            size
        } else {
            self.grid_cells
        };
        let base = self.session.active_directory();
        let (entry, ssh_host) = match entry {
            Some(LaunchTarget::Command(item)) => (Some(item), None),
            Some(LaunchTarget::Ssh(host)) => (None, Some(host)),
            None if direction.is_some() => (None, self.session.active_ssh_host()),
            None => (None, None),
        };
        let cwd = entry
            .and_then(|item| item.cwd.as_ref())
            .map(|path| base.join(path))
            .unwrap_or(base);
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let (command, program) = if let Some(host) = ssh_host {
            (host.command(), PaneProgram::Ssh(host.clone()))
        } else {
            let command = entry.map_or_else(
                || self.options.default_command.clone(),
                |item| item.args.clone(),
            );
            let program = command.first().context("missing shell executable")?.clone();
            (command, PaneProgram::Local(program))
        };
        let kitty_graphics = self
            .options
            .kitty_graphics
            .for_local_pty(ssh_host.is_none());
        // Starting a shell can block the GUI thread while the old PTY keeps
        // producing output. Retain the source before that wait and reflow.
        let before = direction.filter(|_| self.animations_enabled).map(|_| {
            let id = self.session.active_id();
            let mut frame = self
                .session
                .frame_with_overscan(self.scroll_phase_enabled(id));
            self.color_frame_selection(&mut frame);
            (self.session.visible(), id, frame)
        });
        let reservation = self.session.reserve_pane();
        let (session, forms) = spawn_terminal(
            &self.options,
            (command, kitty_graphics),
            &cwd,
            cells,
            self.renderer.cell_size(),
            reservation.id(),
            self.notifications.clone(),
        )?;
        session.set_output_refresh_rate(self.refresh_rate);
        self.prepare_pane_switch()?;
        let pane_id = self
            .session
            .place_pane(reservation, session, cwd, program, direction);
        if direction.is_some() {
            self.split_transition = before.and_then(|(before, source, frame)| {
                let mut snapshot = Some(frame);
                super::motion::SplitTransition::new(
                    &before,
                    self.session.visible(),
                    self.body_grid((self.size.0, self.size.1)),
                    self.renderer.cell_size(),
                    self.presented_split.as_ref(),
                    self.renderer.card_inset() != 0,
                    |id| (id == source).then(|| snapshot.take()).flatten(),
                )
            });
            if let Some(transition) = &self.split_transition {
                self.presented_split = transition.sample(std::time::Instant::now());
            }
        }
        if let Some(listener) = forms {
            self.form_listeners.insert(pane_id, listener);
        }
        self.relayout_sessions()?;
        self.finish_pane_switch()
    }

    pub(super) fn close_active_pane(&mut self) -> Result<()> {
        let active = self.session.active_id();
        let closing = self
            .animations_enabled
            .then(|| ClosingPane::capture(&self.session, &[active], &self.options.palette))
            .flatten();
        self.prepare_pane_switch()?;
        let outcome = self.session.close_pane(active);
        self.finish_pane_ends(active, outcome, closing)
    }

    pub(super) fn close_active_tab(&mut self) -> Result<()> {
        let Some(tab) = self.session.active_tab_id() else {
            return Ok(());
        };
        self.prepare_pane_switch()?;
        let active = self.session.active_id();
        let outcome = self.session.close_tab(tab);
        self.finish_pane_ends(active, outcome, None)
    }

    pub(super) fn retire_exited(&mut self) -> Result<()> {
        let active = self.session.active_id();
        let mut closing = None;
        let animated = self.animations_enabled;
        let palette = &self.options.palette;
        let outcome = self.session.reap_exited_with(|session, panes| {
            if animated {
                closing = ClosingPane::capture(session, panes, palette);
            }
        });
        self.finish_pane_ends(active, outcome, closing)
    }

    fn finish_pane_ends(
        &mut self,
        active: PaneId,
        outcome: EndOutcome,
        closing: Option<ClosingPane>,
    ) -> Result<()> {
        let panes = outcome.panes();
        for &pane in panes {
            self.renderer.forget_pane_images(pane);
            self.notifications.dnd.forget_pane(pane);
            self.file_drag.forget_pane(pane);
        }
        let natural = outcome.reason() == EndReason::ChildExited;
        if natural {
            self.notifications.apply_clipboard(self.hwnd);
        }
        if panes.is_empty() {
            return Ok(());
        }
        if outcome.last_pane().is_some() {
            self.exit = true;
            // Window teardown closes the last pane's Surface connections
            // after the current event, including any pending form submission.
            self.prune_form_panes(&panes[..panes.len() - 1]);
            self.session_end = Some(outcome);
            return Ok(());
        }
        let active_changed = active != self.session.active_id();
        if natural && active_changed {
            self.restore_terminal_focus();
        }
        self.prune_form_panes(panes);
        if natural {
            self.cancel_pointer();
        }
        if let Some(ClosingPane { layout, id, frame }) = closing {
            let mut snapshot = Some(frame);
            self.split_transition = super::motion::SplitTransition::new(
                &layout,
                self.session.visible(),
                self.body_grid((self.size.0, self.size.1)),
                self.renderer.cell_size(),
                self.presented_split.as_ref(),
                self.renderer.card_inset() != 0,
                |pane| {
                    if pane == id {
                        return snapshot.take();
                    }
                    let mut frame = self.session.session(pane)?.frame_with_overscan(true);
                    self.color_frame_selection(&mut frame);
                    Some(frame)
                },
            );
            self.presented_split = self
                .split_transition
                .as_ref()
                .and_then(|transition| transition.sample(std::time::Instant::now()));
        }
        self.relayout_sessions()?;
        if active_changed {
            self.finish_pane_switch()?;
        }
        Ok(())
    }
}
