use super::Terminal;
mod projection;
mod tracking;

use crate::webview_placement::{Command, Extent, MAX_APC_BYTES, WebviewChange};
use crate::{
    AnchorKind, InlineTicket, RelativeTo, Size, SurfaceLayout, SurfaceUpdate, WebviewError,
};
use laztty_ghostty::{ApcBoundary, ApcWrite, ApcWriteError, GridSpace, Pin};

pub(super) const MAX_PLACEMENTS: usize = 12;
pub(super) const MAX_PENDING_CHANGES: usize = 4096;

pub(super) struct Anchor {
    pub(super) id: InlineTicket,
    pub(super) alternate: bool,
    pub(super) base: AnchorBase,
    pub(super) extent: Extent,
    pub(super) layout: SurfaceLayout,
    mount_seq: u64,
}

pub(super) enum AnchorBase {
    Pinned {
        pin: Pin,
        following: Option<Pin>,
        last_row: u32,
        column: u16,
    },
    Viewport {
        col: u16,
        row: u16,
    },
    Relative(RelativeTo),
}

impl Anchor {
    fn parent(&self) -> Option<InlineTicket> {
        match self.base {
            AnchorBase::Relative(relative) => Some(relative.parent),
            _ => None,
        }
    }
}

enum Retirement {
    Unmount(Option<InlineTicket>),
    Remove,
    Evict,
    Replace,
}

#[derive(Clone, Copy)]
pub(super) enum PlacementChange {
    Mounted(InlineTicket, Extent),
    Unmounted(Option<InlineTicket>),
    Evicted(InlineTicket),
}

impl PlacementChange {
    pub(super) fn public(self) -> WebviewChange {
        match self {
            Self::Mounted(id, extent) => WebviewChange::Mounted {
                instance: id.as_str().to_owned(),
                rows: extent.rows,
                cols: extent.cols,
            },
            Self::Unmounted(instance) => WebviewChange::Unmounted {
                instance: instance.map(|id| id.as_str().to_owned()),
            },
            Self::Evicted(id) => WebviewChange::Evicted {
                instances: vec![id.as_str().to_owned()],
            },
        }
    }
}

impl Terminal {
    pub(super) fn write_vt(&mut self, mut data: &[u8]) {
        while let Some(&first) = data.first() {
            if self.registrations.is_empty() && self.apc_v2.is_none() {
                self.vt_write(data);
                return;
            }
            if self.finish_awaited_apc(first) {
                data = &data[1..];
                continue;
            }
            let alternate = self.apc_v2.as_ref().map(|_| self.native.alternate());
            let maximum = if alternate.is_some() {
                crate::orzma_v2::wire::MAX_APC
            } else {
                MAX_APC_BYTES
            };
            let limit = self.alternate_tail_write_limit(data);
            let step = match self.native.write_until_apc(&data[..limit], false) {
                Ok(step) => step,
                Err(ApcWriteError::Rejected) => {
                    self.apc_payload_len = None;
                    self.vt_write(data);
                    self.reconcile();
                    return;
                }
                Err(ApcWriteError::InvalidProgress) => {
                    // Resume at the first byte never submitted natively.
                    self.apc_payload_len = None;
                    data = &data[limit..];
                    self.reconcile();
                    continue;
                }
            };
            data = &data[step.consumed.len()..];
            self.observe_apc(step, maximum);
            self.check_alternate_tail();
            self.reconcile();
            if let Some(alternate) = alternate {
                let reset = self.collect_apc_vt_events();
                self.update_apc_anchors(reset || alternate != self.native.alternate());
            }
        }
    }

    fn finish_awaited_apc(&mut self, first: u8) -> bool {
        let v2 = self.awaiting_v2.take();
        let legacy = self.awaiting_st.take();
        if first != b'\\' {
            return false;
        }
        if let Some(command) = v2 {
            self.vt_write(&[first]);
            self.dispatch_v2(command);
            self.update_apc_anchors(false);
        } else if let Some(command) = legacy {
            self.vt_write(&[first]);
            self.dispatch(command);
        } else {
            return false;
        }
        true
    }

    fn observe_apc(&mut self, step: ApcWrite<'_>, maximum: usize) {
        if let Some(length) = &mut self.apc_payload_len {
            *length = length.saturating_add(step.payload.len());
            if *length > maximum || !step.payload.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
                self.apc_payload_len = None;
            }
        }
        match step.boundary {
            ApcBoundary::Start => self.apc_payload_len = Some(0),
            ApcBoundary::End(content) if self.apc_payload_len.take().is_some() => {
                self.awaiting_st = content.as_deref().and_then(Command::parse);
                if self.apc_v2.is_some() {
                    self.awaiting_v2 =
                        content.filter(|body| body.starts_with(b"Oa=") || body.starts_with(b"Om="));
                }
            }
            ApcBoundary::End(_) | ApcBoundary::OscEnd { .. } | ApcBoundary::None => {}
        }
    }

    fn alternate_tail_write_limit(&self, data: &[u8]) -> usize {
        if !self.alternate_tail_at_risk() {
            return data.len();
        }
        data.len()
            .min(usize::from(self.native.rows().saturating_sub(1).max(1)))
    }

    fn dispatch(&mut self, command: Command) {
        match command {
            Command::Mount(id, size) => {
                let (col, row) = self.native.cursor_position();
                let _ = self.mount(id, col, row, size);
            }
            Command::Unmount(id) => {
                self.unmount(id);
            }
        }
    }

    pub(crate) fn register(&mut self, id: InlineTicket) -> bool {
        if self.registrations.contains(&id)
            || self.apc_tickets.contains(&id)
            || self.apc_virtuals.contains_key(&id)
        {
            return false;
        }
        if self.registrations.is_empty()
            && self.apc_v2.is_none()
            && !self.native.set_apc_limit(MAX_APC_BYTES)
        {
            return false;
        }
        self.registrations.insert(id)
    }

    pub(crate) fn mount(
        &mut self,
        id: InlineTicket,
        col: u16,
        row: u16,
        extent: Extent,
    ) -> Result<(), WebviewError> {
        self.mount_with(
            id,
            AnchorKind::Active { col, row },
            extent,
            SurfaceLayout::default(),
        )
    }

    pub(crate) fn mount_with(
        &mut self,
        id: InlineTicket,
        kind: AnchorKind,
        extent: Extent,
        layout: SurfaceLayout,
    ) -> Result<(), WebviewError> {
        if !self.registrations.contains(&id) && !self.apc_tickets.contains(&id) {
            return Err(WebviewError::UnknownInstance);
        }
        let previous = self.anchors.iter().find(|anchor| anchor.id == id);
        if previous.is_none() && self.anchors.len() >= MAX_PLACEMENTS {
            return Err(WebviewError::PlacementLimit);
        }
        let alternate = self.native.alternate();
        let base = match kind {
            AnchorKind::Active { col, row } => {
                let pin = self
                    .pin_at(GridSpace::Active, col, row.into())
                    .map_err(|_| WebviewError::InvalidRequest)?;
                let following = if alternate {
                    Self::following_pin(&pin, &self.native)
                } else {
                    None
                };
                AnchorBase::Pinned {
                    pin,
                    following,
                    last_row: row.into(),
                    column: col,
                }
            }
            AnchorKind::Viewport { col, row } => AnchorBase::Viewport { col, row },
            AnchorKind::Relative(relative) => {
                self.check_parent(id, relative.parent, alternate)?;
                AnchorBase::Relative(relative)
            }
        };

        // No mutation of the published placement or its children until
        // validation and acquisition of the replacement pin have succeeded.
        if let Some(old) = previous {
            if old.alternate != alternate {
                self.retire_anchors(&[id], Retirement::Replace);
            }
            self.anchors.retain(|anchor| anchor.id != id);
        }
        self.anchors.push(Anchor {
            id,
            alternate,
            base,
            extent,
            layout,
            mount_seq: self.next_mount_seq,
        });
        self.next_mount_seq = self.next_mount_seq.wrapping_add(1);
        self.changed([PlacementChange::Mounted(id, extent)]);
        Ok(())
    }

    pub(super) fn relocates_apc_parent(&self, id: InlineTicket) -> bool {
        self.anchors
            .iter()
            .any(|anchor| anchor.id == id && anchor.alternate != self.native.alternate())
            && self.has_apc_children(id)
    }

    pub(super) fn has_apc_children(&self, id: InlineTicket) -> bool {
        self.anchors
            .iter()
            .any(|anchor| anchor.parent() == Some(id))
    }

    fn check_parent(
        &self,
        id: InlineTicket,
        parent: InlineTicket,
        alternate: bool,
    ) -> Result<(), WebviewError> {
        if id == parent
            || self
                .anchors
                .iter()
                .any(|anchor| anchor.parent() == Some(id))
        {
            return Err(WebviewError::NestedParent);
        }
        let parent = self
            .anchors
            .iter()
            .find(|anchor| anchor.id == parent)
            .ok_or(WebviewError::UnknownParent)?;
        if parent.parent().is_some() {
            return Err(WebviewError::NestedParent);
        }
        if parent.alternate != alternate {
            return Err(WebviewError::ParentScreen);
        }
        Ok(())
    }

    pub(crate) fn update(
        &mut self,
        id: InlineTicket,
        update: SurfaceUpdate,
    ) -> Result<(), WebviewError> {
        if update == SurfaceUpdate::default() {
            return Err(WebviewError::InvalidRequest);
        }
        if !self.registrations.contains(&id) {
            return Err(WebviewError::UnknownInstance);
        }
        let anchor = self
            .anchors
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or(WebviewError::NotMounted)?;
        let layout = &mut anchor.layout;
        layout.zindex = update.zindex.unwrap_or(layout.zindex);
        layout.offset = update.offset.unwrap_or(layout.offset);
        layout.interactive = update.interactive.or(layout.interactive);
        Ok(())
    }

    pub(crate) fn interactive(&self, id: InlineTicket) -> Option<bool> {
        if !self.registrations.contains(&id) {
            return None;
        }
        if let Some(held) = &self.hold {
            return held.interactive.get(&id).copied();
        }
        self.anchors.iter().find(|a| a.id == id)?.layout.interactive
    }

    pub(crate) fn take_webview_state(&mut self) -> (Vec<WebviewChange>, Vec<(String, bool)>) {
        let changes = self.take_changes();
        let overrides = self
            .delivered
            .iter()
            .filter_map(|&id| {
                let value = self.interactive(id)?;
                Some((id.as_str().to_owned(), value))
            })
            .collect();
        (changes, overrides)
    }

    pub(crate) fn unmount(&mut self, id: Option<InlineTicket>) -> bool {
        if let Some(id) = id {
            if self.apc_tickets.contains(&id) || !self.anchors.iter().any(|a| a.id == id) {
                return false;
            }
            self.retire_anchors(&[id], Retirement::Unmount(Some(id)));
        } else {
            if self.anchors.is_empty() {
                return false;
            }
            let all: Vec<_> = self
                .anchors
                .iter()
                .map(|a| a.id)
                .filter(|id| !self.apc_tickets.contains(id))
                .collect();
            if all.is_empty() {
                return false;
            }
            self.retire_anchors(&all, Retirement::Unmount(None));
        }
        true
    }

    pub(super) fn retire_apc_anchors(&mut self, ids: &[InlineTicket]) {
        if let Some(held) = &mut self.hold {
            held.placed.retain(|id| !ids.contains(id));
            held.interactive.retain(|id, _| !ids.contains(id));
        }
        self.retire_anchors(ids, Retirement::Remove);
    }

    pub(super) fn evict_anchors(&mut self, ids: &[InlineTicket]) {
        self.retire_anchors(ids, Retirement::Evict);
    }

    // Determine all dependencies before dropping a single pin. A child that
    // was also selected by an all-screen operation gets just one eviction.
    fn retire_anchors(&mut self, ids: &[InlineTicket], reason: Retirement) {
        if ids.is_empty() {
            return;
        }
        let children: Vec<_> = self
            .anchors
            .iter()
            .filter(|a| a.parent().is_some_and(|parent| ids.contains(&parent)))
            .map(|a| a.id)
            .collect();
        self.anchors.retain(|a| {
            !children.contains(&a.id)
                && (matches!(reason, Retirement::Replace) || !ids.contains(&a.id))
        });
        // Append a family atomically so that bounded queue compaction cannot
        // synthesize a parent removal before its child eviction is recorded.
        let mut changes: Vec<_> = children
            .iter()
            .copied()
            .map(PlacementChange::Evicted)
            .collect();
        match reason {
            Retirement::Unmount(target) => changes.push(PlacementChange::Unmounted(target)),
            Retirement::Evict => changes.extend(
                ids.iter()
                    .copied()
                    .filter(|id| !children.contains(id))
                    .map(PlacementChange::Evicted),
            ),
            Retirement::Remove | Retirement::Replace => {}
        }
        self.changed(changes);
    }

    pub(crate) fn remove(&mut self, id: InlineTicket) -> bool {
        if !self.registrations.remove(&id) {
            return false;
        }
        if let Some(held) = &mut self.hold {
            held.placed.retain(|old| *old != id);
            held.interactive.remove(&id);
        }
        self.retire_anchors(&[id], Retirement::Remove);
        if matches!(self.awaiting_st, Some(Command::Mount(pending, _) | Command::Unmount(Some(pending))) if pending == id)
        {
            self.awaiting_st = None;
        }
        if self.registrations.is_empty() {
            self.copy.take();
            self.clear_selection();
            self.apc_payload_len = None;
            self.awaiting_st = None;
            if self.apc_v2.is_none() {
                self.native.set_apc_limit(0);
            }
        }
        true
    }

    pub(super) fn changed(&mut self, changes: impl IntoIterator<Item = PlacementChange>) {
        let (queue, delivered) = if let Some(held) = &mut self.hold {
            (&mut held.changes, &held.placed)
        } else {
            (&mut self.changes, &self.delivered)
        };
        queue.extend(changes);
        if queue.len() >= MAX_PENDING_CHANGES {
            compact_changes(queue, delivered, &self.anchors);
        }
    }

    pub(crate) fn take_changes(&mut self) -> Vec<WebviewChange> {
        self.delivered.clear();
        if let Some(held) = &self.hold {
            self.delivered.extend(held.placed.iter().copied());
        } else {
            self.delivered
                .extend(self.anchors.iter().map(|anchor| anchor.id));
        }
        self.changes
            .drain(..)
            .map(PlacementChange::public)
            .collect()
    }
}

fn compact_changes(
    changes: &mut Vec<PlacementChange>,
    delivered: &[InlineTicket],
    anchors: &[Anchor],
) {
    // Keep the first epoch break of each published page in event order,
    // then replay the final mounts. Intermediate pages were never published.
    let mut compacted = Vec::with_capacity(delivered.len() + anchors.len());
    let mut pending = delivered.to_vec();
    for &change in changes.iter() {
        match change {
            PlacementChange::Unmounted(None) => {
                compacted.push(change);
                pending.clear();
                break;
            }
            PlacementChange::Unmounted(Some(id)) | PlacementChange::Evicted(id) => {
                if let Some(index) = pending.iter().position(|old| *old == id) {
                    pending.swap_remove(index);
                    compacted.push(change);
                }
            }
            PlacementChange::Mounted(..) => {}
        }
    }
    for id in pending {
        if !anchors.iter().any(|anchor| anchor.id == id) {
            compacted.push(PlacementChange::Unmounted(Some(id)));
        }
    }
    compacted.extend(
        anchors
            .iter()
            .map(|anchor| PlacementChange::Mounted(anchor.id, anchor.extent)),
    );
    *changes = compacted;
}
