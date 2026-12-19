use super::{Multiplexer, Pane, PaneId, PaneProgram, PaneRect, Tab, TabId};
use crate::{MuxSnapshot, PaneKind, PaneSnapshot, TabSnapshot, ValidatedMux};

#[cfg(test)]
mod tests;

impl<S> Multiplexer<S> {
    pub fn snapshot<T>(
        &self,
        last_location: (TabId, PaneId),
        mut project: impl FnMut(PaneId, &S) -> T,
    ) -> MuxSnapshot<T> {
        MuxSnapshot {
            next_tab_id: self.next_tab_id,
            next_pane_id: self.next_pane_id,
            last_location,
            tabs: self
                .tabs
                .iter()
                .map(|tab| TabSnapshot {
                    id: tab.id,
                    active_pane: tab.active,
                    layout: tab.layout.clone(),
                })
                .collect(),
            panes: self
                .panes
                .iter()
                .map(|(&id, pane)| PaneSnapshot {
                    id,
                    kind: match pane.program {
                        PaneProgram::Local(_) => PaneKind::Local,
                        PaneProgram::Ssh(_) | PaneProgram::SshPlaceholder => {
                            PaneKind::SshPlaceholder
                        }
                    },
                    start_dir: pane.directory.clone(),
                    data: project(id, &pane.session),
                })
                .collect(),
        }
    }

    /// Recompute every tab at the new grid size without starting children.
    pub fn restore<T>(
        validated: ValidatedMux<T>,
        size: (u16, u16),
        mut make_slot: impl FnMut(PaneId, PaneKind, T) -> (S, PaneProgram),
    ) -> Self {
        let ValidatedMux {
            snapshot,
            active_tab,
        } = validated;
        let mut mux = Self {
            panes: snapshot
                .panes
                .into_iter()
                .map(|pane| {
                    let (session, program) = make_slot(pane.id, pane.kind, pane.data);
                    (
                        pane.id,
                        Pane {
                            session,
                            program,
                            directory: pane.start_dir,
                            rect: PaneRect::sized(0, 0),
                            focused_at: 0,
                        },
                    )
                })
                .collect(),
            tabs: snapshot
                .tabs
                .into_iter()
                .map(|tab| Tab {
                    id: tab.id,
                    layout: tab.layout,
                    active: tab.active_pane,
                })
                .collect(),
            active_tab,
            next_tab_id: snapshot.next_tab_id,
            next_pane_id: snapshot.next_pane_id,
            focus_seq: 0,
            size,
        };
        mux.layout(size);
        // The last attached view can differ from the tab's saved selection.
        mux.tabs[active_tab].active = snapshot.last_location.1;
        mux.record_focus(snapshot.last_location.1);
        mux
    }
}
