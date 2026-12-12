use super::Terminal;
use crate::Size;
use crate::inline_anchors::InlineTicket;
use crate::webview_placement::{
    Command, Extent, MAX_APC_BYTES, WebviewChange, WebviewPlacement, WebviewState,
};
use anyhow::{Result, ensure};
use laztty_ghostty::{
    ApcBoundary, ApcWriteError, GridSpace, Pin, Scrollbar, Terminal as NativeTerminal,
};

pub(super) const MAX_PLACEMENTS: usize = 12;
pub(super) const MAX_PENDING_CHANGES: usize = 4096;

pub(super) struct Anchor {
    pub(super) id: InlineTicket,
    pub(super) pin: Pin,
    pub(super) alternate: bool,
    pub(super) column: u16,
    pub(super) extent: Extent,
    pub(super) following: Option<Pin>,
    pub(super) last_row: u32,
}

#[derive(Clone, Copy)]
pub(super) enum PlacementChange {
    Mounted(InlineTicket, Extent),
    Unmounted(Option<InlineTicket>),
    Evicted(InlineTicket),
}

impl PlacementChange {
    fn removed(self, id: InlineTicket) -> Option<Self> {
        match self {
            Self::Unmounted(None) => Some(Self::Unmounted(Some(id))),
            Self::Unmounted(Some(instance)) | Self::Evicted(instance) if instance == id => {
                Some(self)
            }
            _ => None,
        }
    }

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

impl Anchor {
    pub(super) fn following_pin(&self, terminal: &NativeTerminal, rows: u16) -> Option<Pin> {
        let point = self.pin.point(GridSpace::Active)?;
        (point.y + 1 < u32::from(rows))
            .then(|| {
                terminal
                    .pin_at(GridSpace::Active, point.x, point.y + 1)
                    .ok()
            })
            .flatten()
    }

    pub(super) fn visible_origin(
        &self,
        alternate: bool,
        cols: u16,
        scrollbar: Scrollbar,
        preceding: bool,
    ) -> Option<(u16, i32)> {
        if self.alternate != alternate {
            return None;
        }
        let point = self.pin.point(GridSpace::Screen)?;
        let col = self.column(point.x);
        let row = i64::from(point.y) - scrollbar.offset as i64;
        let top = if preceding { -1 } else { 0 };
        (col < cols && row < scrollbar.len as i64 && row + i64::from(self.extent.rows) > top)
            .then_some((col, row as i32))
    }

    pub(super) fn column(&self, physical: u16) -> u16 {
        if self.alternate {
            self.column
        } else {
            physical
        }
    }

    pub(super) fn placement(
        &self,
        alternate: bool,
        cols: u16,
        scrollbar: Scrollbar,
        preceding: bool,
    ) -> Option<WebviewPlacement> {
        let (col, row) = self.visible_origin(alternate, cols, scrollbar, preceding)?;
        Some(WebviewPlacement {
            id: self.id.as_str().to_owned(),
            col,
            row,
            cols: self.extent.cols,
            rows: self.extent.rows,
        })
    }
}

impl Terminal {
    pub(super) fn write_vt(&mut self, mut data: &[u8]) {
        while let Some(&first) = data.first() {
            let watch_inline = self.inline_pending();
            if self.registrations.is_empty() && !watch_inline {
                self.vt_write(data);
                return;
            }
            if let Some(command) = self.awaiting_st.take()
                && first == b'\\'
            {
                self.vt_write(&data[..1]);
                self.dispatch(command);
                data = &data[1..];
                continue;
            }
            if let Some(ticket) = self.inline_forms.awaiting_st.take()
                && first == b'\\'
            {
                self.vt_write(&data[..1]);
                self.bind_inline(ticket);
                data = &data[1..];
                continue;
            }

            let limit = self.alternate_tail_write_limit(data);
            let step = match self.native.write_until_apc(&data[..limit], watch_inline) {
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
            if let Some(length) = &mut self.apc_payload_len {
                *length = length.saturating_add(step.payload.len());
                if *length > MAX_APC_BYTES
                    || !step.payload.iter().all(|byte| (0x20..=0x7e).contains(byte))
                {
                    self.apc_payload_len = None;
                }
            }
            match step.boundary {
                ApcBoundary::Start if !self.registrations.is_empty() => {
                    self.apc_payload_len = Some(0)
                }
                ApcBoundary::End(content) => {
                    if self.apc_payload_len.take().is_some() {
                        self.awaiting_st = content.as_deref().and_then(Command::parse);
                    }
                }
                ApcBoundary::OscEnd { content, needs_st } => {
                    if let Some(ticket) = InlineTicket::parse_osc(&content) {
                        self.inline_end(ticket, needs_st);
                    }
                }
                ApcBoundary::Start | ApcBoundary::None => {}
            }
            self.check_alternate_tail();
            data = &data[step.consumed.len()..];
            self.reconcile();
        }
    }

    fn alternate_tail_write_limit(&self, data: &[u8]) -> usize {
        if !self.alternate_tail_at_risk() {
            return data.len();
        }
        data.len()
            .min(usize::from(self.native.rows().saturating_sub(1).max(1)))
    }

    pub(crate) fn alternate_tail_at_risk(&self) -> bool {
        self.anchors
            .iter()
            .any(|anchor| anchor.alternate && anchor.following.is_none())
            && self.native.alternate()
    }

    fn check_alternate_tail(&mut self) {
        if !self.alternate_tail_at_risk() {
            return;
        }
        let rows = self.native.rows();
        for anchor in &mut self.anchors {
            if anchor.alternate && anchor.following.is_none() {
                anchor.following = anchor.following_pin(&self.native, rows);
            }
        }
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
        if self.registrations.contains(&id) {
            return false;
        }
        if self.registrations.is_empty()
            && !self.inline_pending()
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
    ) -> Result<()> {
        ensure!(self.registrations.contains(&id), "unknown WebView instance");
        let previous = self.anchors.iter().position(|anchor| anchor.id == id);
        ensure!(
            previous.is_some() || self.anchors.len() < MAX_PLACEMENTS,
            "pane WebView placement limit reached"
        );
        let mut anchor = Anchor {
            id,
            pin: self.pin_at(GridSpace::Active, col, row.into())?,
            alternate: self.native.alternate(),
            column: col,
            extent,
            following: None,
            last_row: row.into(),
        };
        if anchor.alternate {
            anchor.following = anchor.following_pin(&self.native, self.native.rows());
        }
        if let Some(previous) = previous {
            self.anchors.remove(previous);
        }
        self.anchors.push(anchor);
        self.changed(PlacementChange::Mounted(id, extent));
        Ok(())
    }

    pub(crate) fn unmount(&mut self, id: Option<InlineTicket>) -> bool {
        let previous = self.anchors.len();
        if let Some(id) = id {
            self.anchors.retain(|anchor| anchor.id != id);
        } else {
            self.anchors.clear();
        }
        let changed = self.anchors.len() != previous;
        if changed {
            self.changed(PlacementChange::Unmounted(id));
        }
        changed
    }

    pub(crate) fn remove(&mut self, id: InlineTicket) -> bool {
        if !self.registrations.remove(&id) {
            return false;
        }
        self.anchors.retain(|anchor| anchor.id != id);
        if matches!(self.awaiting_st, Some(Command::Mount(pending, _) | Command::Unmount(Some(pending))) if pending == id)
        {
            self.awaiting_st = None;
        }
        if self.registrations.is_empty() {
            self.copy.take();
            self.clear_selection();
            self.apc_payload_len = None;
            self.awaiting_st = None;
            if !self.inline_pending() {
                self.native.set_apc_limit(0);
            }
        }
        true
    }

    pub(super) fn changed(&mut self, change: PlacementChange) {
        if let Some(held) = &mut self.hold {
            push_change(&mut held.changes, change, &held.placed, &self.anchors);
        } else {
            push_change(&mut self.changes, change, &self.delivered, &self.anchors);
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

    pub(crate) fn state(&self, id: InlineTicket) -> WebviewState {
        if !self.registrations.contains(&id) {
            WebviewState::Unregistered
        } else if let Some(held) = &self.hold {
            held.state(id)
        } else if let Some(anchor) = self.anchors.iter().find(|anchor| anchor.id == id) {
            if anchor
                .visible_origin(
                    self.native.alternate(),
                    self.native.cols(),
                    self.native.scrollbar(),
                    false,
                )
                .is_some()
            {
                WebviewState::Visible
            } else {
                WebviewState::Hidden
            }
        } else {
            WebviewState::Unplaced
        }
    }

    #[cfg(test)]
    pub(crate) fn placements(&self) -> Vec<WebviewPlacement> {
        self.placements_with_overscan(false)
    }

    pub(crate) fn placements_with_overscan(&self, preceding: bool) -> Vec<WebviewPlacement> {
        if let Some(held) = &self.hold {
            let mut placements = held.placements(&self.registrations);
            if !preceding {
                placements.retain(|view| view.row + i32::from(view.rows) > 0);
            }
            placements
        } else {
            self.live_placements(preceding)
        }
    }

    pub(super) fn live_placements(&self, preceding: bool) -> Vec<WebviewPlacement> {
        if self.anchors.is_empty() {
            return Vec::new();
        }
        let alternate = self.native.alternate();
        let cols = self.native.cols();
        let scrollbar = self.native.scrollbar();
        self.anchors
            .iter()
            .filter_map(|anchor| anchor.placement(alternate, cols, scrollbar, preceding))
            .collect()
    }

    pub(super) fn reconcile(&mut self) {
        let alternate =
            self.anchors.iter().any(|anchor| anchor.alternate) && self.native.alternate();
        let rows = if alternate { self.native.rows() } else { 0 };
        let mut region_top = None;
        let mut evicted = Vec::new();
        let mut anchors = std::mem::take(&mut self.anchors);
        anchors.retain_mut(|anchor| {
            if !anchor.alternate && anchor.pin.has_value() {
                return true;
            }
            let point = alternate
                .then(|| anchor.pin.point(GridSpace::Active))
                .flatten();
            let Some(origin) = point else {
                evicted.push(anchor.id);
                return false;
            };
            // A discarded pin can clamp to the top or move a row above a
            // custom scroll region. A neighboring pin can also coalesce
            // with a valid anchor just outside that region.
            let coalesced = anchor
                .following
                .as_ref()
                .and_then(|next| next.point(GridSpace::Active))
                .is_some_and(|next| origin.y == next.y);
            if coalesced || origin.y < anchor.last_row {
                let top = *region_top.get_or_insert_with(|| self.margin_top().map(u32::from));
                if top.is_some_and(|top| {
                    (coalesced && origin.y >= top) || (origin.y < top && top <= anchor.last_row)
                }) {
                    evicted.push(anchor.id);
                    return false;
                }
                if coalesced {
                    anchor.following = anchor.following_pin(&self.native, rows);
                }
            }
            anchor.last_row = origin.y;
            true
        });
        self.anchors = anchors;
        for instance in evicted {
            self.changed(PlacementChange::Evicted(instance));
        }
    }

    pub(super) fn reconcile_anchors_after_resize(&mut self, size: Size, shorter: bool) {
        let mut evicted = Vec::new();
        self.anchors.retain_mut(|anchor| {
            if anchor.alternate {
                // An alternate-screen placement outside the new height is
                // retired even if the native pin moved into a surviving row.
                if shorter && anchor.last_row >= u32::from(size.rows) {
                    evicted.push(anchor.id);
                    return false;
                }
                if let Some(point) = anchor.pin.point(GridSpace::Active) {
                    let column = anchor.column.min(size.cols - 1);
                    if column != point.x {
                        anchor.pin.move_active(&mut self.native, column, point.y);
                    }
                    anchor.last_row = point.y;
                }
                anchor.following = anchor.following_pin(&self.native, size.rows);
            }
            true
        });
        for id in evicted {
            self.changed(PlacementChange::Evicted(id));
        }
        self.reconcile();
    }
}

fn push_change(
    changes: &mut Vec<PlacementChange>,
    change: PlacementChange,
    delivered: &[InlineTicket],
    anchors: &[Anchor],
) {
    changes.push(change);
    if changes.len() < MAX_PENDING_CHANGES {
        return;
    }
    // Keep breaks in the life of published pages, then replay placements in
    // order. Intermediate pages the host never saw need no controller work.
    let mut compacted = Vec::with_capacity(delivered.len() + anchors.len());
    for &id in delivered {
        if let Some(removal) = changes.iter().rev().find_map(|change| change.removed(id)) {
            compacted.push(removal);
        } else if !anchors.iter().any(|anchor| anchor.id == id) {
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
