use super::{Live, resolve_cwd, tab_order};
use crate::session_wire::{Control, ControlReply, PaneInfo};
use anyhow::{Context, Result, ensure};
use laztty_session::Direction;
use laztty_session::{PaneId, PanePlacement, SshHost};
use std::path::PathBuf;

impl Live {
    pub(super) fn control(&mut self, operation: Control) -> Result<ControlReply> {
        match operation {
            Control::Panes {} => Ok(ControlReply::Panes {
                panes: self.panes(),
            }),
            operation @ (Control::Split { .. } | Control::NewTab { .. }) => {
                self.control_open(operation)
            }
            Control::Focus { pane_id, direction } => {
                self.require_pane(pane_id)?;
                let moved = if let Some(id) = self.focused_view(pane_id) {
                    self.focus_neighbor(id, pane_id, direction)?
                } else {
                    false
                };
                Ok(ControlReply::Focused { moved })
            }
            Control::Resize {
                pane_id,
                direction,
                cells,
            } => {
                ensure!(cells > 0, "resize cells must be positive");
                self.require_pane(pane_id)?;
                let resized = self.adjust_pane(pane_id, direction, cells)?;
                Ok(ControlReply::Resized { resized })
            }
            Control::ActivateTab { pane_id, tab_id } => {
                self.require_pane(pane_id)?;
                let index = (0..self.mux.tab_count())
                    .find(|&index| {
                        self.mux
                            .tab_at(index)
                            .is_some_and(|tab| tab.get() == tab_id)
                    })
                    .context("tab has ended")?;
                self.control_activate(pane_id, index)
            }
            Control::ActivateTabRelative { pane_id, offset } => {
                let tab = self.mux.tab_for_pane(pane_id).context("pane has ended")?;
                let index = self
                    .mux
                    .relative_tab_of(tab, offset)
                    .context("tab has ended")?;
                self.control_activate(pane_id, index)
            }
            Control::ClosePane { pane_id } => {
                ensure!(
                    self.mux.session(pane_id).is_some(),
                    "pane {pane_id} has ended"
                );
                let ended = self.close_pane(pane_id);
                Ok(ControlReply::Closed {
                    session_ended: ended,
                })
            }
            Control::CloseTab { pane_id } => {
                let tab = self.mux.tab_for_pane(pane_id).context("pane has ended")?;
                let ended = self.close_tab(tab);
                Ok(ControlReply::Closed {
                    session_ended: ended,
                })
            }
            Control::ClearScrollback { pane_id } => {
                self.running_terminal(pane_id)?.clear_scrollback();
                Ok(ControlReply::Cleared {})
            }
            Control::SendText { pane_id, text } => {
                ensure!(text.len() <= 256 * 1024, "text exceeds 256 KiB");
                let terminal = self.running_terminal(pane_id)?;
                super::input::write_basic(terminal, super::Input::Text(text))?;
                Ok(ControlReply::Sent {})
            }
            Control::GetText { pane_id, lines } => {
                let text = self.running_terminal(pane_id)?.recent_text(lines)?;
                Ok(ControlReply::Text { text })
            }
        }
    }

    fn control_open(&mut self, operation: Control) -> Result<ControlReply> {
        match operation {
            Control::Split {
                pane_id,
                direction,
                select,
                cwd,
                argv,
            } => {
                self.require_pane(pane_id)?;
                let directory = self.pane_cwd(pane_id, cwd.as_deref())?;
                let view = self.control_view(Some(pane_id), select)?;
                self.open_external(view, Some((pane_id, direction)), argv, directory, None)
            }
            Control::NewTab {
                cwd,
                argv,
                source_pane,
                select,
                ssh_host,
            } => {
                let directory = if let Some(pane) = source_pane {
                    self.require_pane(pane)?;
                    self.pane_cwd(pane, cwd.as_deref())?
                } else {
                    resolve_cwd(self.launch.directory.clone(), cwd.as_deref())
                };
                let view = self.control_view(source_pane, select)?;
                self.open_external(view, None, argv, directory, ssh_host)
            }
            _ => unreachable!("not a launch operation"),
        }
    }

    fn running_terminal(&self, pane: PaneId) -> Result<&laztty_core::TerminalSession> {
        self.require_pane(pane)?;
        self.mux
            .terminal(pane)
            .context("pane has no running terminal")
    }

    fn control_view(&self, source: Option<PaneId>, select: bool) -> Result<Option<u64>> {
        if !select {
            return Ok(None);
        }
        let pane = source.context("--select requires a source pane")?;
        Ok(Some(
            self.focused_view(pane)
                .context("no unique focused view for the source pane")?,
        ))
    }

    fn control_activate(&mut self, pane: PaneId, index: usize) -> Result<ControlReply> {
        self.require_pane(pane)?;
        let view = self
            .focused_view(pane)
            .context("no unique focused view for the source pane")?;
        let moved = self.mux.tab_at(index) != Some(self.views[&view].location.tab);
        if moved {
            self.focus_tab(view, index)?;
        }
        Ok(ControlReply::Activated { moved })
    }

    pub(super) fn close_pane(&mut self, pane: PaneId) -> bool {
        let previous = tab_order(&self.mux);
        let outcome = self.mux.close_pane(pane);
        self.finish_removal(outcome, &previous)
    }

    pub(super) fn close_tab(&mut self, tab: laztty_session::TabId) -> bool {
        let previous = tab_order(&self.mux);
        let outcome = self.mux.close_tab(tab);
        self.finish_removal(outcome, &previous)
    }

    fn panes(&self) -> Vec<PaneInfo> {
        (0..self.mux.tab_count())
            .flat_map(|index| {
                let tab_id = self.mux.tab_at(index).expect("existing tab").get();
                self.mux
                    .visible_in(index)
                    .into_iter()
                    .map(move |placement| {
                        let PanePlacement { id, rect } = placement;
                        PaneInfo {
                            tab_id,
                            pane_id: id,
                            cwd: self
                                .mux
                                .directory(id)
                                .expect("placed pane exists")
                                .to_string_lossy()
                                .into_owned(),
                            program: self.mux.program(id).expect("placed pane exists").to_owned(),
                            rect: [rect.x, rect.y, rect.w, rect.h],
                        }
                    })
            })
            .collect()
    }

    fn require_pane(&self, pane: PaneId) -> Result<()> {
        ensure!(
            self.mux.session(pane).is_some_and(|slot| slot.available()),
            "pane {pane} is unavailable"
        );
        Ok(())
    }

    pub(super) fn focused_view(&self, pane: PaneId) -> Option<u64> {
        let mut focused = self.views.iter().filter_map(|(&id, view)| {
            (view.location.pane == pane && view.input.focused_on(pane)).then_some(id)
        });
        let id = focused.next()?;
        focused.next().is_none().then_some(id)
    }

    fn open_external(
        &mut self,
        view: Option<u64>,
        split: Option<(PaneId, Direction)>,
        argv: Vec<String>,
        cwd: PathBuf,
        requested_ssh: Option<SshHost>,
    ) -> Result<ControlReply> {
        ensure!(
            requested_ssh.is_none() || argv.is_empty(),
            "SSH alias and explicit argv conflict"
        );
        let (argv, ssh_host) = if argv.is_empty() {
            let ssh_host = requested_ssh
                .or_else(|| split.and_then(|(pane, _)| self.mux.ssh_host(pane).cloned()));
            (self.launch.default_command.clone(), ssh_host)
        } else {
            (argv, None)
        };
        let location = self
            .open_pane(view, argv, ssh_host, cwd, split)?
            .context("insufficient space to split pane")?;
        Ok(ControlReply::Created {
            tab_id: location.tab.get(),
            pane_id: location.pane,
        })
    }
}
