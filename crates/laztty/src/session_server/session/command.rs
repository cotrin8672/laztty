use super::{Command, Geometry, Live, Reply, tab_order};
use anyhow::{Context, Result};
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
            Command::FocusTabById(tab) => {
                // A tab that has already closed is simply not selected.
                if let Some(index) = self.mux.tab_index_for_id(tab) {
                    self.focus_tab(id, index)?;
                }
            }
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
            Command::CloseTabById(id) => {
                if let Some(index) = self.mux.tab_index_for_id(id)
                    && let Some(tab) = self.mux.tab_at(index)
                {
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
        let host_desktop = self
            .views
            .get(&id)
            .context("attachment has ended")?
            .host_desktop;
        if host_desktop {
            settings.validate()?;
        } else {
            settings.filter.validate()?;
        }
        let crate::session_wire::Reload {
            default_command,
            style,
            palette_changed,
            color,
            kitty_graphics,
            terminal_settings,
            shell_env,
            filter,
        } = settings;
        self.watch_shell_events(id, filter)?;
        // Display ownership and host settings are separate. The first live view
        // controls shared colors, while the first native host view still owns
        // the shell defaults and graphics resource limits.
        let display =
            (self.views.first_key_value().map(|(&owner, _)| owner) == Some(id)).then(|| {
                self.mux.for_each(|terminal| {
                    if palette_changed {
                        style.apply_palette(terminal);
                        terminal.report_color_scheme_change();
                    }
                    style.apply_cursor(terminal);
                });
                (style, color)
            });
        let first_host = self
            .views
            .iter()
            .find_map(|(&owner, view)| view.host_desktop.then_some(owner));
        let host = (host_desktop && first_host == Some(id)).then_some(
            crate::session_server::launch::HostDefaults {
                command: default_command,
                graphics: kitty_graphics,
                terminal: terminal_settings,
                env: shell_env,
            },
        );
        self.launch.reload(display, host);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::session_server::{
        NewName, Scope,
        tests::{Harness, fixture},
    };
    use crate::session_wire::{LaunchStyle, Reload};
    use laztty_core::{ColorOutput, CursorShape};

    #[test]
    fn older_bridge_can_reload_style_without_owning_host_shell_defaults() {
        let mut harness = Harness::new();
        harness.server.scope = Scope::SshShare;
        let launch = fixture();
        let initial_default = launch.default_command.clone();
        let initial = harness
            .server
            .create(NewName::Explicit("reload-test".into()), launch, None)
            .unwrap();
        let session = initial.session.clone();
        drop(initial);
        let bridge = harness
            .server
            .attach_as(session.clone(), false, false)
            .unwrap();
        let host = harness.server.attach(session.clone(), false).unwrap();
        let settings = |command: Vec<String>| Reload {
            default_command: command,
            style: LaunchStyle {
                foreground: None,
                background: None,
                ansi: [None; 16],
                generate_extended: false,
                cursor: CursorShape::Beam,
                cursor_blinking: false,
                cursor_foreground: None,
                cursor_background: None,
                cursor_border: None,
            },
            palette_changed: false,
            color: ColorOutput::Auto,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            shell_env: std::collections::BTreeMap::from([("PATH".into(), "C:/configured".into())]),
            filter: Default::default(),
        };
        let mut guard = session.lock_live();
        let live = guard.as_mut().unwrap();
        let original_path = live.launch.path();
        live.reload_settings(bridge.id, settings(Vec::new()))
            .unwrap();
        assert_eq!(live.launch.default_command, initial_default);
        assert_eq!(live.launch.path(), original_path);
        let mut updated = initial_default;
        updated.push("--test-threads=1".into());
        live.reload_settings(host.id, settings(updated.clone()))
            .unwrap();
        assert_eq!(live.launch.default_command, updated);
        assert_eq!(live.launch.path().as_deref(), Some("C:/configured"));
    }
}
