//! A stationary cursor is a suffix of an already submitted foreground.
//! Its absence only shortens the draw. Never erase the stored visible end.
use super::{GridCursor, GridCursors, GridPlacement, RuneGrid};
use laztty_display::Cell;
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Anchor {
    grid: (u16, u16),
    cell: (u32, u32),
    placement: GridPlacement,
    caret: (u16, u16),
}

impl Anchor {
    pub(super) fn new(
        grid: (u16, u16),
        cell: (u32, u32),
        placement: GridPlacement,
        stride: u32,
        c: GridCursors<'_>,
    ) -> Option<Self> {
        // Only a single, stationary cursor may disappear as one suffix.
        let caret = c.caret?;
        if stride != 0
            || c.pane.is_some()
            || c.active_position.is_some()
            || c.trail.is_some()
            || !c.extra.is_empty()
            || !c.inactive.is_empty()
            || !c.selection.is_empty()
            || !c.sized_text.is_empty()
        {
            return None;
        }
        Some(Self {
            grid,
            cell,
            placement,
            caret,
        })
    }
}

struct Saved {
    cursor: GridCursor,
    hidden: u32,
    shown: u32,
    sequence: u64,
    emit_key: u64,
    submitted: bool,
    viewport: Option<Weak<Vec<Cell>>>,
}

impl Saved {
    fn matches(&self, c: GridCursor) -> bool {
        let old = self.cursor;
        old.cursor.col == c.cursor.col
            && old.cursor.row == c.cursor.row
            && old.cursor.shape == c.cursor.shape
            && old.cursor.blinking == c.cursor.blinking
            && old.foreground == c.foreground
            && old.background == c.background
            && old.border == c.border
            && old.focused == c.focused
    }
}

#[derive(Default)]
pub(super) struct Blink {
    pub(super) encoded: bool,
    anchor: Option<Anchor>,
    saved: Option<Saved>,
    cells: Vec<Cell>,
}

impl RuneGrid {
    pub(crate) fn grid_submitted(&mut self) {
        if !self.blink.encoded {
            return;
        }
        // The host submits the shared command buffer, so Rune cannot observe it directly.
        self.pipeline.note_first_frame_submitted();
        if let Some(saved) = &mut self.blink.saved {
            saved.submitted = true;
        }
    }

    pub(super) fn replay(
        &mut self,
        anchor: Option<Anchor>,
        cells: &[Cell],
        cursor: Option<GridCursor>,
    ) -> bool {
        let blink = &mut self.blink;
        let Some(saved) = &blink.saved else {
            return false;
        };
        let text = &mut self.runtime.text;
        if saved.submitted
            && anchor == blink.anchor
            && cursor.is_none_or(|c| saved.matches(c))
            && self.pipeline.prepare_seq() == saved.sequence
            && text.emit_key() == saved.emit_key
            && !text.atlas.has_pending_fills()
            && !text.has_pending_smoothing_change()
            && match &saved.viewport {
                Some(owner) => owner
                    .upgrade()
                    .is_some_and(|v| std::ptr::eq(v.as_slice(), cells)),
                None => cells == blink.cells,
            }
        {
            self.foreground.end = if cursor.is_some() {
                saved.shown
            } else {
                saved.hidden
            };
            return true;
        }
        blink.saved = None;
        blink.cells.clear();
        false
    }

    pub(super) fn remember_cursor(
        &mut self,
        anchor: Option<Anchor>,
        cells: &[Cell],
        cursors: GridCursors<'_>,
        hidden: u32,
        changed: bool,
    ) {
        // Avoid copying the viewport on output, motion and resize. Keep at most
        // one bounded snapshot per grid. The first stationary frame just arms it.
        let previous = std::mem::replace(&mut self.blink.anchor, anchor);
        let (Some(key), Some(c)) = (anchor, cursors.active) else {
            return;
        };
        if changed
            || previous != anchor
            || !c.cursor.blinking
            || !c.focused
            || key.caret != (c.cursor.col, c.cursor.row)
            || hidden >= self.foreground.end
            || std::mem::size_of_val(cells) > 8 * 1024 * 1024
        {
            return;
        }
        // A shared Frame already gives us an immutable snapshot identity.
        // A weak reference lets the host reclaim or edit its cells via COW.
        let viewport = cursors
            .frame
            .filter(|f| std::ptr::eq(f.cells.as_slice(), cells))
            .map(|f| Arc::downgrade(&f.cells));
        if viewport.is_none() {
            self.blink.cells.extend_from_slice(cells);
        }
        self.blink.saved = Some(Saved {
            viewport,
            cursor: c,
            hidden,
            shown: self.foreground.end,
            sequence: self.pipeline.prepare_seq(),
            emit_key: self.runtime.text.emit_key(),
            submitted: false,
        });
    }
}
