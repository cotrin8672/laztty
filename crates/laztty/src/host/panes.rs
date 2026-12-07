use super::{Host, PaneId, spawn_terminal};
use anyhow::{Context, Result, ensure};
use laztty_session::{EndOutcome, EndReason};
use winit::window::CursorIcon;

impl Host {
    fn prepare_pane_switch(&mut self) -> Result<()> {
        self.restore_terminal_focus();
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
        self.preedit = None;
        self.composing = false;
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
        entry: Option<&crate::config::LaunchCommand>,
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
        let cwd = entry
            .and_then(|item| item.cwd.as_ref())
            .map_or(base.clone(), |path| base.join(path));
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let command = entry.map_or_else(
            || self.options.default_command.clone(),
            |item| item.args.clone(),
        );
        let program = command.first().context("missing shell executable")?.clone();
        let (session, forms) = spawn_terminal(
            &self.options,
            command,
            &cwd,
            cells,
            self.renderer.cell_size(),
            self.output_proxy.clone(),
            self.notifications.clone(),
        )?;
        session.set_output_refresh_rate(self.refresh_rate);
        self.prepare_pane_switch()?;
        if let Some(direction) = direction {
            self.session.split(session, cwd, program, direction);
        } else {
            self.session.add_tab(session, cwd, program);
        }
        if let Some(listener) = forms {
            self.form_listeners
                .insert(self.session.active_id(), listener);
        }
        self.relayout_sessions()?;
        self.finish_pane_switch()
    }

    pub(super) fn close_active_pane(&mut self) -> Result<()> {
        self.prepare_pane_switch()?;
        let active = self.session.active_id();
        let outcome = self.session.close_pane(active);
        self.finish_pane_ends(active, outcome)
    }

    pub(super) fn close_active_tab(&mut self) -> Result<()> {
        let Some(tab) = self.session.active_tab_id() else {
            return Ok(());
        };
        self.prepare_pane_switch()?;
        let active = self.session.active_id();
        let outcome = self.session.close_tab(tab);
        self.finish_pane_ends(active, outcome)
    }

    pub(super) fn retire_exited(&mut self) -> Result<()> {
        let active = self.session.active_id();
        let outcome = self.session.reap_exited();
        self.finish_pane_ends(active, outcome)
    }

    fn finish_pane_ends(&mut self, active: PaneId, outcome: EndOutcome) -> Result<()> {
        let panes = outcome.panes();
        for &pane in panes {
            self.renderer.forget_pane_images(pane);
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
        self.relayout_sessions()?;
        if active_changed {
            self.finish_pane_switch()?;
        }
        Ok(())
    }
}
