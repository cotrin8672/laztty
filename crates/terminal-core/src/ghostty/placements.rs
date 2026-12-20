use super::Terminal;
mod projection;
mod tracking;

use crate::{
    InlineTicket, Size,
    orzma_v2::wire::{Code, MAX_APC},
    webview_placement::{AnchorKind, Extent, RelativeTo, SurfaceLayout},
};
use laztty_ghostty::{ApcBoundary, ApcWrite, ApcWriteError, GridSpace, Pin};

pub(super) const MAX_PLACEMENTS: usize = 12;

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

impl Terminal {
    pub(super) fn write_vt(&mut self, mut data: &[u8]) {
        if self.apc_v2.is_none() {
            self.vt_write(data);
            return;
        }
        while let Some(&first) = data.first() {
            if self.finish_awaited_apc(first) {
                data = &data[1..];
                continue;
            }
            let alternate = self.native.alternate();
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
            self.observe_apc(step);
            self.check_alternate_tail();
            self.reconcile();
            let reset = self.collect_apc_vt_events();
            self.update_apc_anchors(reset || alternate != self.native.alternate());
        }
    }

    fn finish_awaited_apc(&mut self, first: u8) -> bool {
        let v2 = self.awaiting_v2.take();
        if first != b'\\' {
            return false;
        }
        let Some(command) = v2 else {
            return false;
        };
        self.vt_write(&[first]);
        self.dispatch_v2(command);
        self.update_apc_anchors(false);
        true
    }

    fn observe_apc(&mut self, step: ApcWrite<'_>) {
        if let Some(length) = &mut self.apc_payload_len {
            *length = length.saturating_add(step.payload.len());
            if *length > MAX_APC || !step.payload.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
                self.apc_payload_len = None;
            }
        }
        match step.boundary {
            ApcBoundary::Start => self.apc_payload_len = Some(0),
            ApcBoundary::End(content) if self.apc_payload_len.take().is_some() => {
                self.awaiting_v2 =
                    content.filter(|body| body.starts_with(b"Oa=") || body.starts_with(b"Om="));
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

    pub(super) fn place_anchor(
        &mut self,
        id: InlineTicket,
        kind: AnchorKind,
        extent: Extent,
        layout: SurfaceLayout,
    ) -> Result<(), Code> {
        if self.anchors.len() >= MAX_PLACEMENTS && !self.anchors.iter().any(|a| a.id == id) {
            return Err(Code::Full);
        }
        let alternate = self.native.alternate();
        let base = match kind {
            AnchorKind::Active { col, row } => {
                let pin = self
                    .pin_at(GridSpace::Active, col, row.into())
                    .map_err(|_| Code::Invalid)?;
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
        self.anchors.retain(|anchor| anchor.id != id);
        self.anchors.push(Anchor {
            id,
            alternate,
            base,
            extent,
            layout,
            mount_seq: self.next_mount_seq,
        });
        self.next_mount_seq = self.next_mount_seq.wrapping_add(1);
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
    ) -> Result<(), Code> {
        if id == parent
            || self
                .anchors
                .iter()
                .any(|anchor| anchor.parent() == Some(id))
        {
            return Err(Code::Invalid);
        }
        let parent = self
            .anchors
            .iter()
            .find(|anchor| anchor.id == parent)
            .ok_or(Code::NotFound)?;
        if parent.parent().is_some() {
            return Err(Code::Invalid);
        }
        if parent.alternate != alternate {
            return Err(Code::Invalid);
        }
        Ok(())
    }

    pub(super) fn retire_apc_anchors(&mut self, ids: &[InlineTicket]) {
        if let Some(held) = &mut self.hold {
            held.placed.retain(|id| !ids.contains(id));
        }
        self.evict_anchors(ids);
    }

    pub(super) fn evict_anchors(&mut self, ids: &[InlineTicket]) {
        if !ids.is_empty() {
            self.anchors.retain(|anchor| {
                !ids.contains(&anchor.id)
                    && !anchor.parent().is_some_and(|parent| ids.contains(&parent))
            });
        }
    }
}
