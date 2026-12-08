mod command_results;
mod copy;
mod formatter;
mod grid;
mod history;
mod hold;
mod images;
mod inline_forms;
mod native;
mod pin;
mod properties;
#[cfg(test)]
mod reference_tests;
mod render;
mod render_state;
mod rows;
mod search_capture;
mod selection;
mod viewport;
mod writer;

pub(crate) use native::NativeEvent;

use crate::inline_anchors::InlineTicket;
use crate::webview_placement::{
    Command, Extent, MAX_APC_BYTES, WebviewChange, WebviewPlacement, WebviewState,
};
use crate::{CursorShape, Scroll, Size, frame::ConfiguredColors};
use anyhow::{Result, ensure};
use ghostty_vt_rs_sys as vt;
use grid::GridSpace;
use native::{ApcBoundary, ApcWriteError, NativeTerminal};
use pin::Pin;
use std::collections::HashSet;

const HISTORY_BYTES: usize = usize::MAX;
const HISTORY_LINES: usize = 10_000;
const MAX_PLACEMENTS: usize = 12;
const MAX_PENDING_CHANGES: usize = 4096;

pub(crate) use history::TextHistory;
pub(crate) use hold::SYNCHRONIZED_OUTPUT_MODE;
pub(crate) use rows::RowCommand;
pub(crate) use search_capture::SearchCapture;

pub(crate) struct Terminal {
    apc_payload_len: Option<usize>,
    awaiting_st: Option<Command>,
    inline_forms: inline_forms::InlineAnchors,
    registrations: HashSet<InlineTicket>,
    /// Back to front, ordered by the most recent successful mount of each instance.
    anchors: Vec<Anchor>,
    render: render_state::RenderState,
    changes: Vec<PlacementChange>,
    delivered: Vec<InlineTicket>,
    hold: Option<hold::HeldFrame>,
    mouse_selection: Option<selection::MouseSelection>,
    selection_contents: Option<Vec<u8>>,
    copy: Option<copy::CopyMode>,
    kitty_apc: search_capture::KittyApcPrefix,
    command_results: [command_results::CommandResults; 2],
    attached_viewports: viewport::AttachedViewports,
    // Drop the render state and all tracked pins before their native terminal.
    native: NativeTerminal,
}

// SAFETY: The terminal and its dependent native resources move as one owner.
// The pane's Screen mutex serializes all access, including callbacks on the
// calling thread. Neither the handle nor tracked references cross threads on
// their own, and the callback allocation stays at a stable address.
unsafe impl Send for Terminal {}

struct Anchor {
    id: InlineTicket,
    pin: Pin,
    alternate: bool,
    column: u16,
    extent: Extent,
    following: Option<Pin>,
    last_row: u32,
}

#[derive(Clone, Copy)]
enum PlacementChange {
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

    fn public(self) -> WebviewChange {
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
    fn following_pin(&self, terminal: &native::NativeTerminal, rows: u16) -> Option<Pin> {
        let point = self.pin.point(GridSpace::Active)?;
        (point.y + 1 < u32::from(rows))
            .then(|| Pin::new(terminal, GridSpace::Active, point.x, point.y + 1).ok())
            .flatten()
    }

    fn visible_origin(
        &self,
        alternate: bool,
        cols: u16,
        scrollbar: vt::TerminalScrollbar,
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

    fn column(&self, physical: u16) -> u16 {
        if self.alternate {
            self.column
        } else {
            physical
        }
    }

    fn placement(
        &self,
        alternate: bool,
        cols: u16,
        scrollbar: vt::TerminalScrollbar,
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
    fn handle(&self) -> vt::Terminal {
        self.native.raw()
    }

    fn used_text_sizing(&self) -> bool {
        // SAFETY: The handle is alive for the shared borrow.
        unsafe { vt::ghostty_terminal_used_text_sizing(self.handle()) }
    }

    #[cfg(windows)]
    pub(crate) fn set_text_sizing(&mut self, enabled: bool) {
        // SAFETY: The terminal handle is live and exclusively borrowed.
        unsafe { vt::ghostty_terminal_set_text_sizing(self.handle(), enabled) };
    }

    pub(crate) fn new(size: Size) -> Result<Self> {
        let mut terminal = Self {
            apc_payload_len: None,
            awaiting_st: None,
            inline_forms: Default::default(),
            registrations: HashSet::new(),
            anchors: Vec::new(),
            render: render_state::RenderState::new()?,
            changes: Vec::new(),
            delivered: Vec::new(),
            hold: None,
            mouse_selection: None,
            selection_contents: None,
            copy: None,
            kitty_apc: Default::default(),
            command_results: Default::default(),
            attached_viewports: Default::default(),
            native: NativeTerminal::new(size)?,
        };
        terminal.set_colors(&Default::default());
        terminal.set_default_cursor(CursorShape::Block, true);
        Ok(terminal)
    }

    pub(crate) fn set_colors(&mut self, colors: &ConfiguredColors) {
        let palette: [_; 256] = std::array::from_fn(|i| render::to_vt_rgb(colors.palette(i)));
        self.native.set_colors(
            &palette,
            render::to_vt_rgb(colors.foreground()),
            render::to_vt_rgb(colors.background()),
            colors.cursor.map(render::to_vt_rgb),
        );
    }

    pub(crate) fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool) {
        let shape = match shape {
            CursorShape::Block => vt::CursorStyle::BLOCK,
            CursorShape::Beam => vt::CursorStyle::BAR,
            CursorShape::Underline => vt::CursorStyle::UNDERLINE,
        };
        self.native.set_default_cursor(shape, blinking);
    }

    pub(crate) fn write(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.kitty_apc.observe(data);
        let might_write_selection = self.selection_intersects_active();
        self.write_vt(data);
        self.invalidate_changed_selection(might_write_selection);
    }

    pub(crate) fn write_clipboard_terminator(
        &mut self,
        command: crate::clipboard::ClipboardCommand,
        byte: u8,
    ) -> Option<String> {
        self.native.begin_clipboard(command);
        self.write(&[byte]);
        self.native.end_clipboard()
    }

    pub(crate) fn install_clipboard(
        &mut self,
        backend: std::sync::Arc<dyn crate::ClipboardBackend>,
    ) -> Result<()> {
        self.native.install_clipboard(backend)
    }

    pub(crate) fn clipboard_paste_events(&self) -> bool {
        self.native.clipboard_paste_events()
    }

    pub(crate) fn announce_clipboard(&mut self, contents: &[crate::ClipboardData]) -> Result<()> {
        self.native.announce_clipboard(contents)
    }

    pub(crate) fn remember_paste(&mut self, reply: &[u8], contents: Vec<crate::ClipboardData>) {
        self.native.remember_paste(reply, contents);
    }

    pub(crate) fn write_screen_change(&mut self, data: &[u8]) {
        // Reconcile under the old scrolling region, then observe the new
        // screen or margins before later input can change them again.
        let (final_byte, prefix) = data
            .split_last()
            .expect("screen change includes its final byte");
        self.write(prefix);
        self.write(std::slice::from_ref(final_byte));
    }

    pub(crate) fn at_ground(&self) -> bool {
        self.native.at_ground()
    }

    fn write_vt(&mut self, mut data: &[u8]) {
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
                ApcBoundary::End(command) => {
                    if self.apc_payload_len.take().is_some() {
                        self.awaiting_st = command;
                    }
                }
                ApcBoundary::InlineEnd { ticket, needs_st } => self.inline_end(ticket, needs_st),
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
            .min(usize::from(self.rows().saturating_sub(1).max(1)))
    }

    pub(crate) fn alternate_tail_at_risk(&self) -> bool {
        self.anchors
            .iter()
            .any(|anchor| anchor.alternate && anchor.following.is_none())
            && self.alternate()
    }

    fn check_alternate_tail(&mut self) {
        if !self.alternate_tail_at_risk() {
            return;
        }
        let rows = self.rows();
        for anchor in &mut self.anchors {
            if anchor.alternate && anchor.following.is_none() {
                anchor.following = anchor.following_pin(&self.native, rows);
            }
        }
    }

    fn vt_write(&mut self, data: &[u8]) {
        self.native.write(data);
    }

    fn dispatch(&mut self, command: Command) {
        match command {
            Command::Mount(id, size) => {
                let (col, row) = self.cursor_position();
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
            alternate: self.alternate(),
            column: col,
            extent,
            following: None,
            last_row: row.into(),
        };
        if anchor.alternate {
            anchor.following = anchor.following_pin(&self.native, self.rows());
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

    fn changed(&mut self, change: PlacementChange) {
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
                .visible_origin(self.alternate(), self.cols(), self.scrollbar(), false)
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

    fn live_placements(&self, preceding: bool) -> Vec<WebviewPlacement> {
        if self.anchors.is_empty() {
            return Vec::new();
        }
        let alternate = self.alternate();
        let cols = self.cols();
        let scrollbar = self.scrollbar();
        self.anchors
            .iter()
            .filter_map(|anchor| anchor.placement(alternate, cols, scrollbar, preceding))
            .collect()
    }

    fn reconcile(&mut self) {
        let alternate = self.anchors.iter().any(|anchor| anchor.alternate) && self.alternate();
        let rows = if alternate { self.rows() } else { 0 };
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

    pub(crate) fn scroll_offset(&self) -> usize {
        let scrollbar = self.scrollbar();
        scrollbar
            .total
            .saturating_sub(scrollbar.offset + scrollbar.len) as usize
    }

    pub(crate) fn max_scroll_offset(&self) -> usize {
        self.history_rows() as usize
    }

    pub(crate) fn scroll(&mut self, action: Scroll) {
        self.native.scroll(action);
    }

    pub(crate) fn resize(&mut self, size: Size) -> Result<()> {
        let shorter = size.rows < self.rows();
        self.native.resize(size)?;
        self.reconcile_attached_viewports_after_resize();
        self.observe_hold(None);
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
                        anchor.pin.move_active(&self.native, column, point.y);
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
        self.refresh_selection_contents();
        Ok(())
    }

    pub(crate) fn clear_scrollback(&mut self) {
        if !self.alternate() {
            let selection = self.selected_history();
            self.native.clear_scrollback();
            self.reset_attached_history();
            self.invalidate_purged_selection(selection);
            self.prune_command_results();
            self.reconcile();
        }
    }

    pub(crate) fn write_scrollback_erase(&mut self, data: &[u8]) {
        let (last, prefix) = data
            .split_last()
            .expect("erase command includes its final byte");
        self.write(prefix);
        let selection = self.selected_history();
        self.write(std::slice::from_ref(last));
        if !self.alternate() && self.history_rows() == 0 {
            self.reset_attached_history();
        }
        self.invalidate_purged_selection(selection);
        self.prune_command_results();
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

fn check(result: vt::Result::Type, context: &str) -> Result<()> {
    ensure!(
        result == vt::Result::SUCCESS,
        "libghostty-vt could not {context} ({result})"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Screen;

    const INSTANCE: &[u8] = b"0123456789abcdef0123456789abcdef";
    const MOUNT: &[u8] = b"\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=3,c=4\x1b\\";
    const UNMOUNT: &[u8] = b"\x1b_Ounmount;n=0123456789abcdef0123456789abcdef\x1b\\";

    impl Terminal {
        fn visible_origin(&self) -> Option<(u16, i32)> {
            self.placements()
                .first()
                .map(|anchor| (anchor.col, anchor.row))
        }
    }

    fn terminal(cols: u16, rows: u16) -> (Terminal, InlineTicket) {
        let mut terminal = Terminal::new(Size::new(cols, rows).unwrap()).unwrap();
        let id = InlineTicket::parse(INSTANCE).unwrap();
        assert!(terminal.register(id));
        (terminal, id)
    }

    #[test]
    fn applies_apc_at_the_cursor_before_processing_trailing_output() {
        let input = [b"\x1b[3;5H", MOUNT, b"\x1b[1;1H"].concat();
        for chunk in 1..=input.len() {
            let (mut terminal, _) = terminal(10, 5);
            for data in input.chunks(chunk) {
                terminal.write(data);
            }
            let anchor = terminal.placements().into_iter().next().unwrap();
            assert_eq!(
                (anchor.col, anchor.row, anchor.cols, anchor.rows),
                (4, 2, 4, 3)
            );
        }
    }

    #[test]
    fn aborted_and_malformed_apc_do_not_place() {
        let (mut terminal, id) = terminal(10, 5);
        let without_slash = &MOUNT[..MOUNT.len() - 1];
        terminal.write(without_slash);
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
        terminal.write(b"[1;1H");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);

        let payload = &MOUNT[..MOUNT.len() - 2];
        for invalid in [
            b"\x18".as_slice(),
            b"\x1a",
            b"\x9c",
            b"\x7f\x1b\\",
            b"\x07\x1b\\",
        ] {
            terminal.write(&[payload, invalid].concat());
            assert_eq!(terminal.state(id), WebviewState::Unplaced, "{invalid:?}");
        }
        terminal.write(b"\x1b^Omount;n=0123456789abcdef0123456789abcdef,r=3,c=4\x1b\\");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn processes_mount_and_unmount_in_stream_order() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(&[MOUNT, UNMOUNT].concat());
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
        terminal.write(&[UNMOUNT, b"\x1b[2;3H", MOUNT].concat());
        assert_eq!(terminal.visible_origin(), Some((2, 1)));
        terminal.write(b"\x1b_Ounmount;n=1123456789abcdef0123456789abcdef\x1b\\");
        assert_eq!(terminal.visible_origin(), Some((2, 1)));
        terminal.write(b"\x1b_Ounmount\x1b\\");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn rejects_mounts_without_a_current_pane_registration() {
        let (mut terminal, id) = terminal(10, 5);
        let other = InlineTicket::parse(b"1123456789abcdef0123456789abcdef").unwrap();
        assert!(!terminal.register(id));
        assert!(
            terminal
                .mount(other, 0, 0, Extent::new(3, 2).unwrap())
                .is_err()
        );
        terminal.write(b"\x1b_Omount;n=1123456789abcdef0123456789abcdef,r=3,c=4\x1b\\");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);

        terminal.write(&MOUNT[..MOUNT.len() - 1]);
        assert!(terminal.remove(id));
        assert_eq!(terminal.state(id), WebviewState::Unregistered);
        terminal.write(MOUNT);
        assert!(terminal.register(id));
        terminal.write(b"\\");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn placement_clips_across_the_same_ghostty_viewport_as_the_cells() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(b"\x1b[2;3HM\x1b[2;3H");
        terminal.write(MOUNT);
        terminal.write(b"\x1b[5;1H\r\n1\r\n2\r\n3");
        assert_eq!(terminal.visible_origin(), Some((2, -2)));
        terminal.write(b"\r\n4");
        assert_eq!(terminal.state(id), WebviewState::Hidden);
        terminal.scroll(Scroll::Delta(4));
        let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
        let frame = terminal.frame(&screen).unwrap();
        let [anchor] = frame.webviews.as_slice() else {
            panic!("expected one placement")
        };
        assert_eq!((frame.scroll_offset, anchor.col, anchor.row), (4, 2, 1));
        assert_eq!(frame.cells[12].text, "M");
        terminal.clear_scrollback();
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn inactive_primary_pin_reflows_and_resumes_after_alternate_screen() {
        let (mut terminal, id) = terminal(8, 6);
        terminal.write(b"0123456789abcdef\x1b[2;4H");
        terminal.write(MOUNT);
        assert_eq!(terminal.visible_origin(), Some((3, 1)));
        terminal.write(b"\x1b[?1049h\x1b[Halt");
        assert_eq!(terminal.state(id), WebviewState::Hidden);
        terminal.resize(Size::new(6, 6).unwrap()).unwrap();
        terminal.write(b"\x1b[?1049l");
        let frame = terminal
            .frame(&Screen::new(Size::new(6, 6).unwrap()).unwrap())
            .unwrap();
        let [anchor] = frame.webviews.as_slice() else {
            panic!("expected one placement")
        };
        assert_eq!((anchor.col, anchor.row), (5, 1));
        assert_eq!(frame.cells[11].text, "b");
    }

    #[test]
    fn alternate_pin_moves_with_output_and_is_discarded_on_exit() {
        let (mut terminal, id) = terminal(10, 8);
        terminal.write(b"\x1b[?1049h\x1b[5;4HM");
        let extent = Extent::new(4, 3).unwrap();
        terminal.mount(id, 3, 4, extent).unwrap();
        assert!(terminal.mount(id, 10, 4, extent).is_err());
        assert_eq!(terminal.visible_origin(), Some((3, 4)));
        terminal.write(b"\x1b[2S");
        assert_eq!(terminal.visible_origin(), Some((3, 2)));
        terminal.write(b"\x1b[8S");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
        terminal.mount(id, 1, 1, extent).unwrap();
        terminal.write_screen_change(b"\x1b[?1049l");
        terminal.write(b"\x1b[?1049h");
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn alternate_blank_anchor_survives_exact_clamp_until_the_next_scroll() {
        let (terminal, id) = terminal(10, 3);
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        screen.ghostty = terminal;
        screen.write_output(b"\x1b[?1049h");
        let extent = Extent::new(4, 3).unwrap();
        screen.ghostty.mount(id, 0, 2, extent).unwrap();
        screen.write_output(b"\x1b[2S");
        assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
        screen.write_output(b"\x1b[Hpaint\x1b[2K");
        assert_eq!(screen.ghostty.visible_origin(), Some((0, 0)));
        screen.write_output(b"\x1b[3;1H\n");
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);

        screen.ghostty.mount(id, 0, 2, extent).unwrap();
        screen.write_output(b"\x1b[3S");
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn alternate_anchor_above_subregion_stays_mounted_if_only_region_scrolls() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(b"\x1b[?1049h\x1b[2;5r\x1b[5;1H");
        terminal
            .mount(id, 0, 0, Extent::new(4, 3).unwrap())
            .unwrap();
        terminal.write(b"one\r\ntwo\r\nthree\r\nfour\r\n");
        assert_eq!(terminal.visible_origin(), Some((0, 0)));
    }

    #[test]
    fn socket_mount_uses_absolute_active_coordinates_and_shares_apc_lifetime() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(b"\x1b[2;4r\x1b[?6h");
        let extent = Extent::new(4, 3).unwrap();
        terminal.mount(id, 2, 0, extent).unwrap();
        assert_eq!(terminal.visible_origin(), Some((2, 0)));
        terminal.write(UNMOUNT);
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
        terminal.write(MOUNT);
        assert_eq!(terminal.visible_origin(), Some((0, 1)));
        assert!(terminal.unmount(Some(id)));
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    fn instance(number: usize) -> InlineTicket {
        InlineTicket::parse(format!("{number:032x}").as_bytes()).unwrap()
    }

    #[test]
    fn placement_limit_counts_hidden_primary_instances_and_allows_remounting_at_capacity() {
        let mut terminal = Terminal::new(Size::new(10, 5).unwrap()).unwrap();
        let ids: Vec<_> = (0..=MAX_PLACEMENTS).map(instance).collect();
        let extent = Extent::new(3, 2).unwrap();
        for &id in &ids {
            assert!(terminal.register(id));
        }
        for &id in &ids[..7] {
            terminal.mount(id, 1, 1, extent).unwrap();
        }
        terminal.write(b"\x1b[?1049h");
        for &id in &ids[7..MAX_PLACEMENTS] {
            terminal.mount(id, 2, 2, extent).unwrap();
        }
        assert_eq!(terminal.state(ids[0]), WebviewState::Hidden);
        assert_eq!(terminal.placements().len(), 5);
        assert!(terminal.mount(ids[MAX_PLACEMENTS], 0, 0, extent).is_err());

        terminal.mount(ids[7], 3, 3, extent).unwrap();
        let top = terminal.placements().pop().unwrap();
        assert_eq!((top.id.as_str(), top.col, top.row), (ids[7].as_str(), 3, 3));
        terminal.write(format!("\x1b_Ounmount;n={}\x1b\\", ids[6].as_str()).as_bytes());
        terminal.mount(ids[MAX_PLACEMENTS], 0, 0, extent).unwrap();

        terminal.write(b"\x1b[?1049l");
        assert_eq!(terminal.state(ids[7]), WebviewState::Unplaced);
        assert_eq!(terminal.state(ids[5]), WebviewState::Visible);
        assert_eq!(terminal.state(ids[6]), WebviewState::Unplaced);
        assert_eq!(terminal.placements().len(), 6);
    }

    #[test]
    fn overlapping_placements_keep_mount_order_in_frames_and_failed_remounts_are_atomic() {
        let (mut terminal, first) = terminal(10, 5);
        let second = instance(2);
        assert!(terminal.register(second));
        let extent = Extent::new(3, 2).unwrap();
        terminal.mount(first, 0, 0, extent).unwrap();
        terminal.write(format!("\x1b_Omount;n={},r=2,c=3\x1b\\", second.as_str()).as_bytes());
        let screen = Screen::new(Size::new(10, 5).unwrap()).unwrap();
        let frame = terminal.frame(&screen).unwrap();
        assert_eq!(frame.webviews, terminal.placements());
        assert_eq!(frame.webviews.last().unwrap().id, second.as_str());

        terminal.write(MOUNT);
        let placements = terminal.placements();
        assert_eq!(placements.last().unwrap().id, first.as_str());
        assert!(terminal.mount(second, 10, 0, extent).is_err());
        assert_eq!(terminal.placements(), placements);
        assert!(terminal.remove(second));
        assert_eq!(terminal.placements(), [placements[1].clone()]);
    }

    #[test]
    fn removing_a_registration_does_not_cancel_a_different_pending_apc() {
        let (mut terminal, first) = terminal(10, 5);
        let second = instance(2);
        assert!(terminal.register(second));
        let mount = format!("\x1b_Omount;n={},r=2,c=3\x1b", second.as_str());
        terminal.write(mount.as_bytes());
        assert!(terminal.remove(first));
        terminal.write(b"\\");
        assert_eq!(terminal.state(second), WebviewState::Visible);

        assert!(terminal.register(first));
        terminal.write(mount.as_bytes());
        assert!(terminal.remove(second));
        assert!(terminal.register(second));
        terminal.write(b"\\");
        assert_eq!(terminal.state(second), WebviewState::Unplaced);
    }

    #[test]
    fn alternate_discard_and_unmount_all_are_isolated_to_the_pane() {
        let (mut terminal, primary) = terminal(10, 5);
        let discarded = instance(2);
        let later = instance(3);
        let extent = Extent::new(3, 2).unwrap();
        assert!(terminal.register(discarded));
        assert!(terminal.register(later));
        terminal.mount(primary, 3, 0, extent).unwrap();

        terminal.write(b"\x1b[?1049h");
        terminal.mount(discarded, 1, 1, extent).unwrap();
        terminal.mount(later, 2, 4, extent).unwrap();
        terminal.write(b"\x1b[2S");
        assert_eq!(terminal.state(discarded), WebviewState::Unplaced);
        assert_eq!(terminal.state(later), WebviewState::Visible);
        assert_eq!(terminal.visible_origin(), Some((2, 2)));
        assert_eq!(terminal.state(primary), WebviewState::Hidden);

        let (mut other_pane, same_id) = self::terminal(10, 5);
        assert_eq!(same_id, primary);
        other_pane.mount(same_id, 0, 0, extent).unwrap();
        terminal.write(b"\x1b_Ounmount\x1b\\\x1b[?1049l");
        assert_eq!(terminal.state(primary), WebviewState::Unplaced);
        assert_eq!(terminal.state(later), WebviewState::Unplaced);
        assert!(terminal.placements().is_empty());
        assert_eq!(other_pane.state(same_id), WebviewState::Visible);
    }

    #[test]
    fn lifecycle_preserves_mount_unmount_remount_in_one_read() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(&[MOUNT, UNMOUNT, MOUNT].concat());
        let instance = id.as_str().to_owned();
        let mounted = WebviewChange::Mounted {
            instance: instance.clone(),
            rows: 3,
            cols: 4,
        };
        assert_eq!(
            terminal.take_changes(),
            [
                mounted.clone(),
                WebviewChange::Unmounted {
                    instance: Some(instance)
                },
                mounted,
            ]
        );
        assert!(terminal.take_changes().is_empty());
    }

    #[test]
    fn lifecycle_reports_explicit_all_and_retirements_separately() {
        let (mut terminal, id) = terminal(10, 5);
        terminal.write(b"\x1b[?1049h");
        terminal.write(MOUNT);
        terminal.take_changes();
        terminal.write(b"\x1b[?1049l");
        assert_eq!(
            terminal.take_changes(),
            [WebviewChange::Evicted {
                instances: vec![id.as_str().to_owned()]
            }]
        );
        terminal.write(MOUNT);
        terminal.take_changes();
        terminal.write(b"\x1b_Ounmount\x1b\\");
        assert_eq!(
            terminal.take_changes(),
            [WebviewChange::Unmounted { instance: None }]
        );
    }

    #[test]
    fn lifecycle_overflow_preserves_epoch_breaks_for_published_pages_only() {
        let (mut terminal, first) = terminal(10, 5);
        let second = instance(2);
        assert!(terminal.register(second));
        let extent = Extent::new(3, 2).unwrap();
        terminal.mount(first, 0, 0, extent).unwrap();
        terminal.mount(second, 0, 0, extent).unwrap();
        terminal.take_changes();
        assert!(terminal.unmount(Some(first)));
        for _ in 1..MAX_PENDING_CHANGES {
            terminal.mount(first, 0, 0, extent).unwrap();
        }
        assert_eq!(
            terminal.take_changes(),
            [
                WebviewChange::Unmounted {
                    instance: Some(first.as_str().to_owned())
                },
                WebviewChange::Mounted {
                    instance: second.as_str().to_owned(),
                    rows: 2,
                    cols: 3
                },
                WebviewChange::Mounted {
                    instance: first.as_str().to_owned(),
                    rows: 2,
                    cols: 3
                },
            ]
        );
    }

    #[test]
    fn alternate_line_edits_move_only_anchors_inside_the_scroll_margins() {
        use crate::control_strings::ControlStrings;

        let (mut native, outside) = terminal(10, 10);
        let moved = instance(2);
        let evicted = instance(3);
        assert!(native.register(moved));
        assert!(native.register(evicted));
        let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
        let terminal = &mut screen.ghostty;
        let extent = Extent::new(3, 2).unwrap();
        terminal.mount(outside, 0, 0, extent).unwrap();
        terminal.mount(moved, 0, 4, extent).unwrap();
        terminal.mount(evicted, 0, 7, extent).unwrap();
        terminal.take_changes();

        for byte in b"\x1b[5;1H\x1b[2L" {
            controls.advance(&mut screen, &[*byte]);
        }
        let frame = screen.frame();
        assert_eq!(
            frame
                .webviews
                .iter()
                .map(|view| view.row)
                .collect::<Vec<_>>(),
            [0, 6]
        );
        assert_eq!(frame.cells[60].text, "M");
        let terminal = &mut screen.ghostty;
        assert_eq!(
            terminal.take_changes(),
            [WebviewChange::Evicted {
                instances: vec![evicted.as_str().to_owned()]
            }]
        );

        controls.advance(&mut screen, b"\x1b[5;1H\x1b[2M");
        assert_eq!(screen.frame().webviews[1].row, 4);
        assert_eq!(screen.frame().cells[40].text, "M");
        controls.advance(&mut screen, b"\x1b[5;1H\x1b[M");
        assert_eq!(screen.frame().webviews.len(), 1);
        assert_eq!(screen.frame().webviews[0].id, outside.as_str());
    }

    #[test]
    fn alternate_partial_scroll_up_down_respects_the_active_margins() {
        use crate::control_strings::ControlStrings;

        let (mut native, id) = terminal(10, 10);
        native.write(b"\x1b[?1049h\x1b[3;8r\x1b[5;1HM");
        native.mount(id, 0, 4, Extent::new(3, 2).unwrap()).unwrap();
        let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[2T");
        assert_eq!(screen.frame().webviews[0].row, 6);
        assert_eq!(screen.frame().cells[60].text, "M");
        controls.advance(&mut screen, b"\x1b[2S");
        assert_eq!(screen.frame().webviews[0].row, 4);
        assert_eq!(screen.frame().cells[40].text, "M");
    }

    #[test]
    fn alternate_partial_reverse_index_and_linefeed_retire_the_dropped_row() {
        use crate::control_strings::ControlStrings;

        let (mut native, id) = terminal(10, 10);
        let outside = instance(2);
        assert!(native.register(outside));
        native.write(b"\x1b[?1049h\x1b[3;8r\x1b[3;1HM");
        let extent = Extent::new(3, 2).unwrap();
        native.mount(outside, 0, 1, extent).unwrap();
        native.mount(id, 0, 2, extent).unwrap();
        let mut screen = Screen::new(Size::new(10, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[3;1H\x1bM");
        assert_eq!(screen.frame().webviews[1].row, 3);
        assert_eq!(screen.frame().cells[30].text, "M");
        controls.advance(&mut screen, b"\x1b[8;1H\n");
        assert_eq!(screen.frame().webviews[1].row, 2);
        assert_eq!(screen.frame().cells[20].text, "M");
        controls.advance(&mut screen, b"\n");
        assert_eq!(screen.frame().webviews.len(), 1);
        assert_eq!(screen.frame().webviews[0].id, outside.as_str());
    }

    #[test]
    fn primary_partial_insert_delete_carry_actual_native_text_under_the_view() {
        use crate::control_strings::ControlStrings;

        let (native, id) = terminal(14, 10);
        let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[3;8r\x1b[5;5HM");
        screen
            .ghostty
            .mount(id, 4, 4, Extent::new(2, 1).unwrap())
            .unwrap();

        for chunk in [b"\x1b[5;1H\x1b[".as_slice(), b"L"] {
            controls.advance(&mut screen, chunk);
        }
        let frame = screen.frame();
        assert_eq!(frame.webviews[0].row, 5);
        assert_eq!(frame.cells[5 * 14 + 4].text, "M");

        controls.advance(&mut screen, b"\x1b[M");
        assert_eq!(screen.frame().webviews[0].row, 4);
        controls.advance(&mut screen, b"\x1b[M");
        assert!(screen.frame().webviews.is_empty());
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn alternate_linefeed_inside_left_right_margins_carries_only_affected_cells() {
        use crate::control_strings::ControlStrings;

        let (mut native, id) = terminal(14, 10);
        let outside = instance(2);
        assert!(native.register(outside));
        let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(
            &mut screen,
            b"\x1b[?1049h\x1b[3;8r\x1b[?69h\x1b[3;9s\x1b[5;5HM",
        );
        let terminal = &mut screen.ghostty;
        let extent = Extent::new(2, 1).unwrap();
        terminal.mount(outside, 0, 4, extent).unwrap();
        terminal.mount(id, 4, 4, extent).unwrap();

        controls.advance(&mut screen, b"\x1b[8;5H\n");
        let frame = screen.frame();
        assert_eq!(
            frame
                .webviews
                .iter()
                .map(|view| view.row)
                .collect::<Vec<_>>(),
            [4, 3]
        );
        assert_eq!(frame.cells[3 * 14 + 4].text, "M");
        controls.advance(&mut screen, b"\x1bD\x1bE");
        assert_eq!(screen.frame().webviews[0].id, outside.as_str());
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn ignored_or_explicit_zero_row_commands_never_reposition_anchors() {
        use crate::control_strings::ControlStrings;

        let (native, id) = terminal(14, 10);
        let mut screen = Screen::new(Size::new(14, 10).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[?1049h\x1b[5;1HM\x1b[5;1H");
        screen
            .ghostty
            .mount(id, 0, 4, Extent::new(2, 1).unwrap())
            .unwrap();
        for command in [
            b"\x1b[1;2T".as_slice(),
            b"\x1b[1:2S",
            b"\x1b[0L",
            b"\x1b[0M",
            b"\x1b[0T",
            b"\x1b[0S",
        ] {
            for byte in command {
                controls.advance(&mut screen, std::slice::from_ref(byte));
            }
            let frame = screen.frame();
            assert_eq!(frame.webviews[0].row, 4, "{command:?}");
            assert_eq!(frame.cells[4 * 14].text, "M", "{command:?}");
        }
    }

    #[test]
    fn alternate_width_clipping_does_not_move_the_anchor_column() {
        let (mut terminal, id) = terminal(8, 6);
        terminal.write(b"\x1b[?1049h\x1b[HabcdeXYM");
        terminal
            .mount(id, 7, 0, Extent::new(2, 1).unwrap())
            .unwrap();
        terminal.take_changes();
        terminal.resize(Size::new(6, 6).unwrap()).unwrap();
        assert_eq!(terminal.state(id), WebviewState::Hidden);
        assert!(terminal.placements().is_empty());
        assert!(terminal.take_changes().is_empty());
        terminal.resize(Size::new(8, 6).unwrap()).unwrap();
        assert_eq!(terminal.visible_origin(), Some((7, 0)));
        assert!(terminal.take_changes().is_empty());
    }

    #[test]
    fn an_alternate_shrink_evicts_placements_below_the_new_height() {
        let (mut terminal, id) = terminal(8, 6);
        terminal.write(b"\x1b[?1049h\x1b[H");
        terminal
            .mount(id, 0, 5, Extent::new(2, 1).unwrap())
            .unwrap();
        terminal.take_changes();
        terminal.resize(Size::new(8, 4).unwrap()).unwrap();
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
        assert_eq!(
            terminal.take_changes(),
            [WebviewChange::Evicted {
                instances: vec![id.as_str().to_owned()]
            }]
        );
        terminal.resize(Size::new(8, 6).unwrap()).unwrap();
        assert_eq!(terminal.state(id), WebviewState::Unplaced);
    }

    #[test]
    fn background_provenance_is_preserved_when_compositing() {
        let (mut terminal, _) = terminal(8, 6);
        terminal.write(b"\x1b[7mI\x1b[27mN\x1b[48;2;20;22;26mE\x1b[49mD");
        let frame = terminal
            .frame(&Screen::new(Size::new(8, 6).unwrap()).unwrap())
            .unwrap();
        let [inverse, normal, explicit, reset, ..] = frame.cells.as_slice() else {
            panic!("expected viewport cells")
        };
        assert_eq!(inverse.bg, frame.default_fg);
        assert!(!inverse.default_background);
        assert!(normal.default_background);
        assert_eq!(explicit.bg, frame.default_bg);
        assert!(!explicit.default_background);
        assert_eq!(reset.bg, frame.default_bg);
        assert!(reset.default_background);
    }

    #[test]
    fn synchronized_output_freezes_cells_geometry_and_lifecycle_in_the_middle_of_a_read() {
        use crate::control_strings::ControlStrings;

        let (native, id) = terminal(10, 6);
        let mut screen = Screen::new(Size::new(10, 6).unwrap()).unwrap();
        screen.ghostty = native;
        let mut controls = ControlStrings::default();
        let first = [
            b"A".as_slice(),
            MOUNT,
            b"\x1b[?2026h\x1b[HB\x1b[3;5H",
            UNMOUNT,
            MOUNT,
        ]
        .concat();
        controls.advance(&mut screen, &first);
        let frame = screen.frame();
        assert_eq!(frame.cells[0].text, "A");
        assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (1, 0));
        let native = &mut screen.ghostty;
        assert_eq!(native.placements(), frame.webviews);
        let instance = id.as_str().to_owned();
        let mounted = WebviewChange::Mounted {
            instance: instance.clone(),
            rows: 3,
            cols: 4,
        };
        assert_eq!(native.take_changes(), std::slice::from_ref(&mounted));

        controls.advance(&mut screen, b"\x1b[?2026l\x1b[?2026h\x1b[HC");
        let frame = screen.frame();
        assert_eq!(frame.cells[0].text, "B");
        assert_eq!((frame.webviews[0].col, frame.webviews[0].row), (4, 2));
        let native = &mut screen.ghostty;
        assert_eq!(
            native.take_changes(),
            [
                WebviewChange::Unmounted {
                    instance: Some(instance)
                },
                mounted
            ]
        );
        assert!(native.release_render_hold());
        assert_eq!(screen.frame().cells[0].text, "C");
    }

    #[test]
    fn synchronized_output_preserves_the_fractional_row_and_its_webview_hit_geometry() {
        let (terminal, id) = terminal(10, 3);
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        screen.ghostty = terminal;
        screen.write_output(b"A");
        screen
            .ghostty
            .mount(id, 0, 0, Extent::new(2, 1).unwrap())
            .unwrap();
        screen.write_output(b"\r\nB\r\nC\r\nD");
        screen.scroll_fraction = 0.25;
        let before = screen.frame_with_overscan(true);
        assert_eq!(before.preceding.as_ref().unwrap().cells[0].text, "A");
        assert_eq!((before.webviews[0].col, before.webviews[0].row), (0, -1));
        assert_eq!(before.scroll_fraction, 0.25);

        let mut controls = crate::control_strings::ControlStrings::default();
        controls.advance(&mut screen, b"\x1b[?2026h\x1b[1;1HZ\x1b[1;5H");
        controls.advance(&mut screen, UNMOUNT);
        controls.advance(&mut screen, MOUNT);
        let held = screen.frame_with_overscan(true);
        assert_eq!(held.preceding.as_ref().unwrap().cells[0].text, "A");
        assert_eq!(held.cells[0].text, "B");
        assert_eq!(held.scroll_fraction, 0.25);
        assert_eq!(
            screen.ghostty.placements_with_overscan(true),
            before.webviews
        );
        assert!(screen.ghostty.placements().is_empty());

        controls.advance(&mut screen, b"\x1b[?2026l");
        let committed = screen.frame_with_overscan(true);
        assert_eq!(committed.cells[0].text, "Z");
        assert_eq!(
            (committed.webviews[0].col, committed.webviews[0].row),
            (4, 0)
        );
    }
}
