use super::{Live, resolve_cwd};
use crate::{
    config::Direction,
    session_wire::{Control, ControlReply, PaneInfo},
};
use anyhow::{Context, Result, ensure};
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
                let directory = self.mux.directory(pane_id).context("pane has ended")?;
                self.open_external(
                    Some((pane_id, direction)),
                    argv,
                    resolve_cwd(directory, cwd.as_deref()),
                )
            }
            Control::NewTab { cwd, argv } => {
                let directory = resolve_cwd(self.launch.directory.clone(), cwd.as_deref());
                self.open_external(None, argv, directory)
            }
            Control::Focus { pane_id, direction } => {
                self.require_pane(pane_id)?;
                let moved = if let Some(id) = self.focused_view(pane_id) {
                    self.mux.activate(pane_id);
                    self.focus_neighbor(id, direction)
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
                let previous = self.mux.active_id();
                self.mux.activate(pane_id);
                let resized = self.adjust(direction, cells);
                self.mux.activate(previous);
                Ok(ControlReply::Resized { resized: resized? })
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
            self.mux
                .session(pane)
                .is_some_and(|terminal| !terminal.exited()),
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
        let previous = self.mux.active_id();
        let direction = split.map(|(pane, direction)| {
            self.mux.activate(pane);
            direction
        });
        let (argv, ssh_host) = if argv.is_empty() {
            let ssh_host = direction.and_then(|_| self.mux.active_ssh_host().cloned());
            (self.launch.default_command.clone(), ssh_host)
        } else {
            (argv, None)
        };
        let result = self.open_pane(argv, ssh_host, cwd, direction);
        self.mux.activate(previous);
        let pane_id = result?.context("insufficient space to split pane")?;
        let tab_id = self
            .mux
            .tab_for_pane(pane_id)
            .expect("created pane has a tab")
            .get();
        self.layout_changed();
        Ok(ControlReply::Created { tab_id, pane_id })
    }
}
