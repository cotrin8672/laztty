use super::{Direction, EndOutcome, Multiplexer, PaneId, TabId};
use crate::SshHost;
use anyhow::Result;
use laztty_core::{TerminalProgress, TerminalSession};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

/// A restored pane can participate in layout before its child starts.
pub trait TerminalSlot {
    fn terminal(&self) -> Option<&TerminalSession>;

    fn resize_terminal(&self, cols: u16, rows: u16) -> Result<()> {
        self.terminal()
            .map_or(Ok(()), |terminal| terminal.resize(cols, rows))
    }
}

impl TerminalSlot for TerminalSession {
    fn terminal(&self) -> Option<&TerminalSession> {
        Some(self)
    }
}

impl<T: TerminalSlot> Multiplexer<T> {
    pub fn terminal(&self, id: PaneId) -> Option<&TerminalSession> {
        self.session(id)?.terminal()
    }

    pub fn resize_all(&mut self, size: (u16, u16), cell_size: (u32, u32)) -> Result<()> {
        let previous = self.size;
        self.for_each(|session| session.set_cell_size(cell_size.0, cell_size.1));
        self.layout(size);
        if let Err(error) = self.resize_terminals() {
            self.layout(previous);
            self.rollback_resize_terminals();
            return Err(error);
        }
        Ok(())
    }

    fn resize_terminals(&self) -> Result<()> {
        for pane in self.panes.values() {
            pane.session
                .resize_terminal(pane.rect.w.max(2), pane.rect.h.max(1))?;
        }
        Ok(())
    }

    fn rollback_resize_terminals(&self) {
        for pane in self.panes.values() {
            let _ = pane
                .session
                .resize_terminal(pane.rect.w.max(2), pane.rect.h.max(1));
        }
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
            self.rollback_resize_terminals();
            return Err(error);
        }
        Ok(true)
    }

    pub fn for_each(&self, mut visit: impl FnMut(&TerminalSession)) {
        self.for_each_pane(|_, session| visit(session));
    }

    pub fn for_each_pane(&self, mut visit: impl FnMut(PaneId, &TerminalSession)) {
        for (&id, pane) in &self.panes {
            if let Some(session) = pane.session.terminal() {
                visit(id, session);
            }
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
            let terminal = pane.session.terminal();
            TabInfo {
                id: tab.id,
                active: index == active_tab,
                summary: TabSummary {
                    directory: terminal
                        .and_then(TerminalSession::display_directory)
                        .map_or_else(
                            || pane.directory.to_string_lossy().into_owned(),
                            |s| s.to_string(),
                        ),
                    program: pane.program.as_str().into(),
                    program_status: terminal.and_then(TerminalSession::program_status_summary),
                    progress: terminal.and_then(TerminalSession::progress),
                    ssh_host: pane
                        .program
                        .ssh_host()
                        .map(SshHost::as_str)
                        .map(str::to_owned),
                },
            }
        })
    }

    #[track_caller]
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
                .terminal()
                .and_then(TerminalSession::working_directory)
                .unwrap_or_else(|| pane.directory.clone()),
        )
    }

    /// Clear inactive sessions' dirty notifications too: otherwise their first
    /// output would keep later output/exit notifications coalesced indefinitely.
    pub fn drain_inactive(&self) {
        let Some(active) = self.try_active_id() else {
            return;
        };
        self.for_each_pane(|id, session| {
            if id != active {
                session.acknowledge_redraw();
            }
        });
    }

    pub fn reap_exited(&mut self) -> EndOutcome<T> {
        self.reap_exited_if(|_| true)
    }

    /// Consult `ready` only for exited children. Deferred panes stay in the
    /// layout and are considered again on the next reap.
    pub fn reap_exited_if(&mut self, ready: impl Fn(PaneId) -> bool) -> EndOutcome<T> {
        self.reap_where_with(Self::slot_exited, ready, |_, _| {})
    }

    pub fn reap_exited_with(
        &mut self,
        before_remove: impl FnOnce(&Self, &[PaneId]),
    ) -> EndOutcome<T> {
        self.reap_where_with(Self::slot_exited, |_| true, before_remove)
    }

    fn slot_exited(slot: &T) -> bool {
        slot.terminal().is_some_and(TerminalSession::exited)
    }
}
