use super::{Direction, EndOutcome, Multiplexer, PaneId, TabId};
use crate::SshHost;
use anyhow::Result;
use laztty_core::{TerminalProgress, TerminalSession};
use serde::{Deserialize, Serialize};
use std::{ops::Deref, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSummary {
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TerminalProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
}

pub struct TabInfo {
    pub id: TabId,
    pub active: bool,
    pub summary: TabSummary,
}

impl From<TabInfo> for TabSummary {
    fn from(info: TabInfo) -> Self {
        info.summary
    }
}

impl Multiplexer {
    pub fn resize_all(&mut self, size: (u16, u16), cell_size: (u32, u32)) -> Result<()> {
        self.for_each(|session| session.set_cell_size(cell_size.0, cell_size.1));
        self.layout(size);
        self.resize_terminals()
    }

    fn resize_terminals(&self) -> Result<()> {
        for pane in self.panes.values() {
            pane.session
                .resize(pane.rect.w.max(2), pane.rect.h.max(1))?;
        }
        Ok(())
    }

    pub fn adjust_and_resize(&mut self, direction: Direction, cells: i32) -> Result<bool> {
        self.adjust_pane_and_resize(self.active_id(), direction, cells)
    }

    /// Move the divider on the axis nearest `pane` toward `direction`.
    pub fn adjust_pane_and_resize(
        &mut self,
        id: PaneId,
        direction: Direction,
        cells: i32,
    ) -> Result<bool> {
        self.resize_divider_and_terminals(id, direction, cells, true)
    }

    /// Move the divider on the `direction` side of `pane` by `cells`, as a
    /// pointer drag does. Unlike `adjust_pane_and_resize`, it never falls back
    /// to the divider on the opposite side.
    pub fn drag_divider_and_resize(
        &mut self,
        pane: PaneId,
        direction: Direction,
        cells: i32,
    ) -> Result<bool> {
        self.resize_divider_and_terminals(pane, direction, cells, false)
    }

    fn resize_divider_and_terminals(
        &mut self,
        id: PaneId,
        direction: Direction,
        cells: i32,
        nearest_axis: bool,
    ) -> Result<bool> {
        let Some((tab_index, before)) = self.resize_divider(id, direction, cells, nearest_axis)
        else {
            return Ok(false);
        };
        if let Err(error) = self.resize_terminals() {
            self.tabs[tab_index].layout = before;
            self.layout(self.size);
            let _ = self.resize_terminals();
            return Err(error);
        }
        Ok(true)
    }

    pub fn for_each(&self, mut visit: impl FnMut(&TerminalSession)) {
        for pane in self.panes.values() {
            visit(&pane.session);
        }
    }

    pub fn for_each_pane(&self, mut visit: impl FnMut(PaneId, &TerminalSession)) {
        for (&id, pane) in &self.panes {
            visit(id, &pane.session);
        }
    }

    pub fn tab_info(&self) -> impl Iterator<Item = TabInfo> + '_ {
        self.tab_info_for(self.active_tab, |index, _| self.tabs[index].active)
    }

    pub fn tab_info_for(
        &self,
        active_tab: usize,
        pane_for: impl Fn(usize, TabId) -> PaneId,
    ) -> impl Iterator<Item = TabInfo> {
        self.tabs.iter().enumerate().map(move |(index, tab)| {
            let pane = &self.panes[&pane_for(index, tab.id)];
            TabInfo {
                id: tab.id,
                active: index == active_tab,
                summary: TabSummary {
                    directory: pane.session.display_directory().map_or_else(
                        || pane.directory.to_string_lossy().into_owned(),
                        |s| s.to_string(),
                    ),
                    program: pane.program.as_str().into(),
                    program_status: pane.session.program_status_summary(),
                    progress: pane.session.progress(),
                    ssh_host: pane
                        .program
                        .ssh_host()
                        .map(SshHost::as_str)
                        .map(str::to_owned),
                },
            }
        })
    }

    pub fn active_directory(&self) -> PathBuf {
        self.directory(self.active_id())
            .expect("active pane exists")
    }

    pub fn directory(&self, id: PaneId) -> Option<PathBuf> {
        let pane = self.panes.get(&id)?;
        // A remote shell's reported path is only for display.
        if pane.program.ssh_host().is_some() {
            return Some(pane.directory.clone());
        }
        Some(
            pane.session
                .working_directory()
                .unwrap_or_else(|| pane.directory.clone()),
        )
    }

    /// Clear inactive sessions' dirty notifications too: otherwise their first
    /// output would keep later output/exit notifications coalesced indefinitely.
    pub fn drain_inactive(&self) {
        let active = self.active_id();
        for (&id, pane) in &self.panes {
            if id != active {
                pane.session.acknowledge_redraw();
            }
        }
    }

    pub fn reap_exited(&mut self) -> EndOutcome {
        self.reap_exited_with(|_, _| {})
    }

    pub fn reap_exited_with(&mut self, before_remove: impl FnOnce(&Self, &[PaneId])) -> EndOutcome {
        self.reap_where_with(TerminalSession::exited, before_remove)
    }
}

impl Deref for Multiplexer {
    type Target = TerminalSession;
    fn deref(&self) -> &Self::Target {
        &self.panes[&self.active_id()].session
    }
}
