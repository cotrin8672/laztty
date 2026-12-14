//! Operations that follow Ghostty rows apply only to grid-pinned roots.
use super::{AnchorBase, GridSpace, Pin, Size, Terminal};
use laztty_ghostty::Terminal as NativeTerminal;

impl Terminal {
    pub(in crate::ghostty) fn following_pin(pin: &Pin, terminal: &NativeTerminal) -> Option<Pin> {
        let point = pin.point(GridSpace::Active)?;
        if point.y + 1 >= u32::from(terminal.rows()) {
            return None;
        }
        terminal
            .pin_at(GridSpace::Active, point.x, point.y + 1)
            .ok()
    }

    pub(crate) fn alternate_tail_at_risk(&self) -> bool {
        self.anchors.iter().any(|anchor| {
            anchor.alternate
                && matches!(
                    anchor.base,
                    AnchorBase::Pinned {
                        following: None,
                        ..
                    }
                )
        }) && self.native.alternate()
    }

    pub(super) fn check_alternate_tail(&mut self) {
        if !self.alternate_tail_at_risk() {
            return;
        }
        for anchor in &mut self.anchors {
            if anchor.alternate
                && let AnchorBase::Pinned { pin, following, .. } = &mut anchor.base
                && following.is_none()
            {
                *following = Self::following_pin(pin, &self.native);
            }
        }
    }

    pub(in crate::ghostty) fn reconcile(&mut self) {
        let alternate =
            self.anchors.iter().any(|anchor| anchor.alternate) && self.native.alternate();
        let mut region_top = None;
        let mut evicted = Vec::new();
        let mut anchors = std::mem::take(&mut self.anchors);
        for anchor in &mut anchors {
            if anchor.alternate && !alternate {
                evicted.push(anchor.id);
                continue;
            }
            let AnchorBase::Pinned {
                pin,
                following,
                last_row,
                ..
            } = &mut anchor.base
            else {
                continue;
            };
            if !anchor.alternate {
                if !pin.has_value() {
                    evicted.push(anchor.id);
                }
                continue;
            }
            let Some(origin) = pin.point(GridSpace::Active) else {
                evicted.push(anchor.id);
                continue;
            };
            // A discarded pin can clamp to the top or move a row above a
            // custom scroll region. A neighboring pin can also coalesce
            // with a valid anchor just outside that region.
            let coalesced = following
                .as_ref()
                .and_then(|next| next.point(GridSpace::Active))
                .is_some_and(|next| origin.y == next.y);
            if coalesced || origin.y < *last_row {
                let top = *region_top.get_or_insert_with(|| self.margin_top().map(u32::from));
                if top.is_some_and(|top| {
                    (coalesced && origin.y >= top) || (origin.y < top && top <= *last_row)
                }) {
                    evicted.push(anchor.id);
                    continue;
                }
                if coalesced {
                    *following = Self::following_pin(pin, &self.native);
                }
            }
            *last_row = origin.y;
        }
        self.anchors = anchors;
        self.evict_anchors(&evicted);
    }

    pub(in crate::ghostty) fn reconcile_anchors_after_resize(&mut self, size: Size, shorter: bool) {
        let mut evicted = Vec::new();
        for anchor in self.anchors.iter_mut().filter(|a| a.alternate) {
            let AnchorBase::Pinned {
                pin,
                following,
                last_row,
                column,
            } = &mut anchor.base
            else {
                continue;
            };
            // An alternate-screen pin outside the new height is retired
            // even if the native pin moved into a surviving row.
            if shorter && *last_row >= u32::from(size.rows) {
                evicted.push(anchor.id);
                continue;
            }
            if let Some(point) = pin.point(GridSpace::Active) {
                let column = (*column).min(size.cols - 1);
                if column != point.x && !pin.move_active(&mut self.native, column, point.y) {
                    evicted.push(anchor.id);
                    continue;
                }
                *last_row = point.y;
            }
            *following = Self::following_pin(pin, &self.native);
        }
        self.evict_anchors(&evicted);
        self.reconcile();
    }
}
