use super::{Access, Command, Geometry, Live, Reply, tab_order};
use anyhow::{Context, Result, ensure};
use laztty_session::{Direction, PaneId, TabId};

impl Live {
    // Session::command holds the lock and handles recovery, authorization
    // and persistence. Route ordinary commands against the sending view.
    pub(super) fn apply(
        &mut self,
        id: u64,
        source: Option<PaneId>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        let location = self
            .views
            .get(&id)
            .context("attachment has ended")?
            .location;
        match command {
            Command::Reload(settings) => self.reload_settings(id, *settings)?,
            Command::Resize { grid, cell_px } => {
                self.resize_view(id, Geometry::new(grid, cell_px)?)?
            }
            Command::TakeSize => {
                self.apply_geometry(self.views[&id].preferred)?;
                self.size_owner = Some(id);
            }
            Command::History { pane, action } => return self.history(id, pane, action),
            Command::CopyOutput {
                pane,
                col,
                row,
                scroll_offset,
                screen_revision,
            } => {
                let reply =
                    self.copy_output(location.tab, pane, col, row, scroll_offset, screen_revision)?;
                return Ok((reply, false));
            }
            Command::KittyDnd {
                pane,
                input,
                fallback_paths,
            } => self.drop_input(id, location.tab, pane, input, &fallback_paths)?,
            Command::PasteClipboard => self.paste_clipboard(id, source.unwrap_or(location.pane))?,
            Command::SetOrzmaApc { pane, allowed } => {
                ensure!(
                    source.is_none() && self.views[&id].access == Access::Owner,
                    "offline APC requires an owner window"
                );
                ensure!(
                    pane == location.pane && self.mux.is_local_program(pane),
                    "offline APC requires the selected local pane"
                );
                let terminal = self.mux.terminal(pane).context("pane has ended")?;
                let grant = self
                    .launch
                    .surfaces
                    .set_apc_grant(id, pane, terminal, allowed);
                tracing::debug!(
                    target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                    pane, allowed, accepted = grant.is_ok(), error = ?grant.as_ref().err(),
                    "Orzma APC owner decision"
                );
                grant?;
                self.launch.notify_ready();
            }

            Command::Input {
                pane,
                input,
                follow_selection,
            } => return self.route_input(id, location.pane, pane, follow_selection, input),
            Command::InspectProgram(_)
            | Command::CancelPreparation(_)
            | Command::DecideProgram { .. }
            | Command::UseShell(_) => {
                unreachable!("handled before applying ordinary commands")
            }
            Command::FocusPane(pane) => self.focus_pane(id, pane)?,
            Command::FocusDirection(direction) => {
                self.focus_direction(id, location.pane, direction)?
            }
            Command::FocusTab(index) => self.focus_tab(id, index)?,
            Command::RelativeTab(delta) => self.relative_tab(id, location.tab, delta)?,
            Command::NewTab => self.open_default(id, location.pane, None)?,
            Command::OpenSsh(host) => {
                self.open(id, location.pane, Vec::new(), Some(host), None, None)?
            }
            Command::Split(direction) => self.open_default(id, location.pane, Some(direction))?,
            Command::Open { split, argv, cwd } => {
                self.open(id, location.pane, argv, None, cwd.as_deref(), split)?
            }
            Command::Adjust { direction, cells } => {
                self.adjust_pane(location.pane, direction, cells)?;
            }
            Command::AdjustPane {
                pane,
                direction,
                cells,
            } => {
                if self.mux.drag_divider_and_resize(pane, direction, cells)? {
                    self.layout_changed();
                }
            }
            Command::ClosePane(pane) => {
                let previous_tabs = tab_order(&self.mux);
                let outcome = self.mux.close_pane(pane);
                return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
            }
            Command::CloseTab { pane } => {
                if let Some(tab) = self.mux.tab_for_pane(pane) {
                    let previous_tabs = tab_order(&self.mux);
                    let outcome = self.mux.close_tab(tab);
                    return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
                }
            }
        }
        Ok((Reply::Ok, false))
    }

    fn resize_view(&mut self, id: u64, requested: Geometry) -> Result<()> {
        self.views
            .get_mut(&id)
            .context("attachment has ended")?
            .preferred = requested;
        if self.size_owner == Some(id) {
            self.apply_geometry(requested)?;
        }
        Ok(())
    }

    fn focus_direction(&mut self, id: u64, pane: PaneId, direction: Direction) -> Result<()> {
        if !self.focus_neighbor(id, pane, direction)?
            && let Some(view) = self.views.get(&id)
        {
            view.wake.notify();
        }
        Ok(())
    }

    fn relative_tab(&mut self, id: u64, tab: TabId, delta: i32) -> Result<()> {
        let index = self
            .mux
            .relative_tab_of(tab, delta)
            .context("tab has ended")?;
        self.focus_tab(id, index)
    }

    fn open_default(&mut self, id: u64, pane: PaneId, split: Option<Direction>) -> Result<()> {
        // Only a split inherits the source pane's SSH host. A new tab is local.
        let ssh_host = split.and_then(|_| self.mux.ssh_host(pane).cloned());
        self.open(
            id,
            pane,
            self.launch.default_command.clone(),
            ssh_host,
            None,
            split,
        )
    }

    fn reload_settings(&mut self, id: u64, settings: crate::session_wire::Reload) -> Result<()> {
        settings.validate()?;
        let crate::session_wire::Reload {
            default_command,
            style,
            palette_changed,
            color,
            kitty_graphics,
            filter,
        } = settings;
        self.watch_shell_events(id, filter)?;
        // Attachment IDs increase monotonically. The oldest remaining
        // local owner controls shared settings, independent of PTY sizing.
        let owner = self
            .views
            .iter()
            .find(|(_, view)| view.access == Access::Owner);
        if !matches!(owner, Some((&owner, _)) if owner == id) {
            return Ok(());
        }
        self.mux.for_each(|terminal| {
            if palette_changed {
                style.apply_palette(terminal);
            }
            style.apply_cursor(terminal);
        });
        self.launch
            .reload(default_command, style, color, kitty_graphics);
        Ok(())
    }
}
