use super::{Live, resolve_cwd};
use crate::session_wire::{Control, ControlReply, PaneInfo};
use anyhow::{Context, Result, ensure};
use laztty_session::Direction;
use laztty_session::{PaneId, PanePlacement};
use std::path::PathBuf;

impl Live {
    pub(super) fn control(&mut self, operation: Control) -> Result<ControlReply> {
        match operation {
            Control::Panes {} => Ok(ControlReply::Panes {
                panes: self.panes(),
            }),
            Control::Split {
                pane_id,
                direction,
                cwd,
                argv,
            } => {
                self.require_pane(pane_id)?;
                let directory = self.pane_cwd(pane_id, cwd.as_deref())?;
                self.open_external(Some((pane_id, direction)), argv, directory)
            }
            Control::NewTab { cwd, argv } => {
                let directory = resolve_cwd(self.launch.directory.clone(), cwd.as_deref());
                self.open_external(None, argv, directory)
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
        }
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
        split: Option<(PaneId, Direction)>,
        argv: Vec<String>,
        cwd: PathBuf,
    ) -> Result<ControlReply> {
        let (argv, ssh_host) = if argv.is_empty() {
            let ssh_host = split.and_then(|(pane, _)| self.mux.ssh_host(pane).cloned());
            (self.launch.default_command.clone(), ssh_host)
        } else {
            (argv, None)
        };
        let location = self
            .open_pane(None, argv, ssh_host, cwd, split)?
            .context("insufficient space to split pane")?;
        Ok(ControlReply::Created {
            tab_id: location.tab.get(),
            pane_id: location.pane,
        })
    }
}
