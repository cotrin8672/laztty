//! Logical layout only. The caller projects its own durable pane data and
//! supplies fresh slots at restore time. No runtime session needs serde.
#![warn(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
#![cfg_attr(not(test), warn(clippy::unwrap_used))]

use crate::{PaneId, TabId};
use anyhow::{Result, ensure};
use kukaku::LayoutNode;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

pub(crate) const MAX_PANES: usize = 1024;
pub(crate) const MAX_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MuxSnapshot<T> {
    pub next_tab_id: u64,
    pub next_pane_id: PaneId,
    pub last_location: (TabId, PaneId),
    pub tabs: Vec<TabSnapshot>,
    pub panes: Vec<PaneSnapshot<T>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabSnapshot {
    pub id: TabId,
    pub active_pane: PaneId,
    pub layout: LayoutNode<PaneId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneSnapshot<T> {
    pub id: PaneId,
    pub kind: PaneKind,
    pub start_dir: PathBuf,
    pub data: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneKind {
    Local,
    SshPlaceholder,
}

/// The validated layout cannot be modified or deserialized directly.
pub struct ValidatedMux<T> {
    pub(crate) snapshot: MuxSnapshot<T>,
    #[cfg(feature = "runtime")]
    pub(crate) active_tab: usize,
}

impl<T> ValidatedMux<T> {
    pub fn last_location(&self) -> (TabId, PaneId) {
        self.snapshot.last_location
    }
}

impl<T> MuxSnapshot<T> {
    /// Transform the per-pane payload while keeping the layout and identity counters.
    pub fn map_data<U>(self, mut project: impl FnMut(PaneId, T) -> U) -> MuxSnapshot<U> {
        MuxSnapshot {
            next_tab_id: self.next_tab_id,
            next_pane_id: self.next_pane_id,
            last_location: self.last_location,
            tabs: self.tabs,
            panes: self
                .panes
                .into_iter()
                .map(|pane| PaneSnapshot {
                    id: pane.id,
                    kind: pane.kind,
                    start_dir: pane.start_dir,
                    data: project(pane.id, pane.data),
                })
                .collect(),
        }
    }

    /// Validate layout invariants before constructing any slots. The storage
    /// layer bounds input bytes and validates paths and application data.
    pub fn validate(self) -> Result<ValidatedMux<T>> {
        ensure!(
            self.panes.len() <= MAX_PANES && self.tabs.len() <= self.panes.len(),
            "invalid mux size"
        );
        // Leave half the ID space for subsequent infallible live allocations.
        ensure!(
            i64::try_from(self.next_tab_id).is_ok() && i64::try_from(self.next_pane_id).is_ok(),
            "mux ID space exhausted"
        );
        let mut remaining = BTreeSet::new();
        for pane in &self.panes {
            ensure!(
                pane.id < self.next_pane_id && remaining.insert(pane.id),
                "invalid pane ID {}",
                pane.id
            );
        }
        let (last_tab, last_pane) = self.last_location;
        let mut active_tab = None;
        let mut tabs = BTreeSet::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            ensure!(
                tab.id.get() < self.next_tab_id && tabs.insert(tab.id),
                "invalid tab ID {}",
                tab.id.get()
            );
            check_tree(&tab.layout, 0, &mut remaining)?;
            tab.layout
                .validate()
                .map_err(|err| anyhow::anyhow!("invalid layout: {err:?}"))?;
            ensure!(
                tab.layout.contains_pane(tab.active_pane),
                "active pane outside tab"
            );
            if tab.id == last_tab {
                ensure!(tab.layout.contains_pane(last_pane), "last pane outside tab");
                active_tab = Some(index);
            }
        }
        ensure!(remaining.is_empty(), "pane missing from layout");
        let _active_tab = active_tab.ok_or_else(|| anyhow::anyhow!("missing last tab"))?;
        Ok(ValidatedMux {
            snapshot: self,
            #[cfg(feature = "runtime")]
            active_tab: _active_tab,
        })
    }
}

// Bound recursion before kukaku walks the tree. Consuming a pane exactly
// once also enforces the leaf budget across all tabs.
fn check_tree(
    node: &LayoutNode<PaneId>,
    depth: usize,
    remaining: &mut BTreeSet<PaneId>,
) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "mux layout too deep");
    match node {
        LayoutNode::Leaf { pane } => {
            ensure!(remaining.remove(pane), "missing or repeated pane {pane}")
        }
        LayoutNode::Split { a, b, .. } => {
            check_tree(a, depth + 1, remaining)?;
            check_tree(b, depth + 1, remaining)?;
        }
    }
    Ok(())
}
