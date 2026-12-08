use super::{EndOutcome, Multiplexer, PaneId, TabId};
use crate::SshHost;
use anyhow::Result;
use laztty_core::{TerminalProgress, TerminalSession};
use std::{ops::Deref, path::PathBuf};

pub struct TabInfo {
    pub id: TabId,
    pub active: bool,
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    pub progress: Option<TerminalProgress>,
    pub ssh_host: Option<String>,
}

impl Multiplexer {
    pub fn resize_all(&mut self, size: (u16, u16), cell_size: (u32, u32)) -> Result<()> {
        self.for_each(|session| session.set_cell_size(cell_size.0, cell_size.1));
        self.layout(size);
        for pane in self.panes.values() {
            pane.session
                .resize(pane.rect.w.max(2), pane.rect.h.max(1))?;
        }
        Ok(())
    }

    pub fn for_each(&self, mut visit: impl FnMut(&TerminalSession)) {
        for pane in self.panes.values() {
            visit(&pane.session);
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
            }
        })
    }

    pub fn active_directory(&self) -> PathBuf {
        let pane = &self.panes[&self.active_id()];
        // A remote shell's reported path is only for display.
        if pane.program.ssh_host().is_some() {
            return pane.directory.clone();
        }
        pane.session
            .working_directory()
            .unwrap_or_else(|| pane.directory.clone())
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
