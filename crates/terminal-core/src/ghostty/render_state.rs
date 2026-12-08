use super::{Terminal, check, images::RenderImages, native::NativeTerminal, vt};
use crate::ImagePlacement;
use anyhow::Result;
use std::{
    cell::{RefCell, RefMut},
    ptr::{from_mut, from_ref, null, null_mut},
    slice,
};

/// Owns a render state and its reusable native iterators.
pub(super) struct RenderState(RefCell<Handles>);

// SAFETY: The pinned Ghostty rendering API permits access from the renderer
// and I/O threads under a shared lock. The pane mutex serializes access to
// these handles and their Terminal, and no live snapshot can cross a thread.
unsafe impl Send for RenderState {}

struct Handles {
    state: vt::RenderState,
    rows: vt::RenderStateRowIterator,
    cells: vt::RenderStateRowCells,
    images: RenderImages,
    overscan: Option<(u16, u16)>,
}

impl Drop for Handles {
    fn drop(&mut self) {
        self.images = RenderImages::default();
        // A failed allocation leaves a null handle, which each free accepts.
        unsafe {
            vt::ghostty_render_state_row_cells_free(self.cells);
            vt::ghostty_render_state_row_iterator_free(self.rows);
            vt::ghostty_render_state_free(self.state);
        }
    }
}

impl RenderState {
    pub(super) fn new() -> Result<Self> {
        let mut handles = Handles {
            state: null_mut(),
            rows: null_mut(),
            cells: null_mut(),
            images: RenderImages::default(),
            overscan: None,
        };
        check(
            unsafe { vt::ghostty_render_state_new(null(), &mut handles.state) },
            "create render state",
        )?;
        check(
            unsafe { vt::ghostty_render_state_row_iterator_new(null(), &mut handles.rows) },
            "create render row iterator",
        )?;
        check(
            unsafe { vt::ghostty_render_state_row_cells_new(null(), &mut handles.cells) },
            "create render cell iterator",
        )?;
        Ok(Self(RefCell::new(handles)))
    }

    fn snapshot<'a>(
        &'a self,
        terminal: &'a Terminal,
        overscan: Option<vt::RenderStateOverscan>,
    ) -> Option<RenderSnapshot<'a>> {
        let mut handles = self.0.try_borrow_mut().ok()?;
        let requested = overscan.map(|value| (value.above, value.below));
        if handles.overscan != requested {
            // SAFETY: OVERSCAN takes a pointer to RenderStateOverscan, copied by the call.
            let value = overscan
                .as_ref()
                .map_or(null(), |value| from_ref(value).cast());
            success(unsafe {
                vt::ghostty_render_state_set(handles.state, vt::RenderStateOption::OVERSCAN, value)
            })?;
            handles.overscan = requested;
        }
        let snapshot = RenderSnapshot {
            handles,
            terminal: &terminal.native,
        };
        // SAFETY: The pane lock serializes the live terminal; the snapshot
        // holds exclusive access to the destination render state.
        success(unsafe {
            vt::ghostty_render_state_update(snapshot.handles.state, terminal.handle())
        })?;
        Some(snapshot)
    }
}

impl Terminal {
    pub(super) fn render_snapshot(
        &self,
        overscan: Option<vt::RenderStateOverscan>,
    ) -> Option<RenderSnapshot<'_>> {
        self.render.snapshot(self, overscan)
    }
}

pub(super) struct RenderSnapshot<'a> {
    handles: RefMut<'a, Handles>,
    terminal: &'a NativeTerminal,
}

impl RenderSnapshot<'_> {
    pub(super) fn images(&mut self) -> Vec<ImagePlacement> {
        let state = self.handles.state;
        // SAFETY: This snapshot keeps the render state and its terminal live
        // and excludes a concurrent update.
        unsafe { self.handles.images.capture(state, self.terminal) }.unwrap_or_default()
    }

    pub(super) fn overscan(&self) -> Option<vt::RenderStateOverscan> {
        let mut value = vt::RenderStateOverscan::default();
        // SAFETY: OVERSCAN writes a RenderStateOverscan to initialized storage.
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::OVERSCAN,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }

    pub(super) fn colors(&self) -> Option<vt::RenderStateColors> {
        let mut value = vt::sized!(vt::RenderStateColors);
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::COLORS,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }

    pub(super) fn cursor(&self) -> Option<vt::RenderStateCursor> {
        let mut value = vt::sized!(vt::RenderStateCursor);
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::CURSOR,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }

    pub(super) fn rows(&mut self) -> Option<RenderRows<'_>> {
        let mut iterator = self.handles.rows;
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::ROW_ITERATOR,
                from_mut(&mut iterator).cast(),
            )
        })?;
        Some(RenderRows {
            iterator,
            cells: &mut self.handles.cells,
        })
    }
}

pub(super) struct RenderRows<'a> {
    iterator: vt::RenderStateRowIterator,
    cells: &'a mut vt::RenderStateRowCells,
}

impl RenderRows<'_> {
    #[inline]
    pub(super) fn next_row(&mut self) -> Option<RenderRow<'_>> {
        if !unsafe { vt::ghostty_render_state_row_iterator_next(self.iterator) } {
            return None;
        }
        Some(RenderRow {
            iterator: self.iterator,
            cells: &mut *self.cells,
        })
    }
}

pub(super) struct RenderRow<'a> {
    iterator: vt::RenderStateRowIterator,
    cells: &'a mut vt::RenderStateRowCells,
}

impl<'a> RenderRow<'a> {
    #[inline]
    pub(super) fn raw(&self) -> Option<PackedRow> {
        let mut value: vt::Row = 0;
        success(unsafe {
            vt::ghostty_render_state_row_get(
                self.iterator,
                vt::RenderStateRowData::RAW,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(PackedRow(value))
    }

    #[inline]
    pub(super) fn raw_cells(&self, cols: u16) -> Option<&'a [PackedCell]> {
        let mut view = vt::CellsView {
            ptr: null(),
            len: 0,
        };
        success(unsafe {
            vt::ghostty_render_state_row_get(
                self.iterator,
                vt::RenderStateRowData::CELLS_RAW,
                from_mut(&mut view).cast(),
            )
        })?;
        if view.len != usize::from(cols) || view.ptr.is_null() {
            return None;
        }
        // SAFETY: CELLS_RAW borrows contiguous owned cells until the next
        // update. PackedCell is transparent and the borrow prevents an update.
        Some(unsafe { slice::from_raw_parts(view.ptr.cast(), view.len) })
    }

    #[inline]
    pub(super) fn cells(&mut self) -> Option<RenderCells<'_>> {
        let mut iterator = *self.cells;
        success(unsafe {
            vt::ghostty_render_state_row_get(
                self.iterator,
                vt::RenderStateRowData::CELLS,
                from_mut(&mut iterator).cast(),
            )
        })?;
        Some(RenderCells {
            iterator,
            _owner: &mut *self.cells,
        })
    }

    #[inline]
    pub(super) fn selection(&self) -> Option<vt::RenderStateRowSelection> {
        let mut value = vt::sized!(vt::RenderStateRowSelection);
        success(unsafe {
            vt::ghostty_render_state_row_get(
                self.iterator,
                vt::RenderStateRowData::SELECTION,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }
}

pub(super) struct RenderCells<'a> {
    iterator: vt::RenderStateRowCells,
    _owner: &'a mut vt::RenderStateRowCells,
}

impl RenderCells<'_> {
    #[inline]
    pub(super) fn next_cell(&mut self) -> Option<RenderCell<'_>> {
        unsafe { vt::ghostty_render_state_row_cells_next(self.iterator) }
            .then_some(RenderCell { cells: self })
    }

    #[inline]
    pub(super) fn select(&mut self, col: u16) -> Option<RenderCell<'_>> {
        success(unsafe { vt::ghostty_render_state_row_cells_select(self.iterator, col) })?;
        Some(RenderCell { cells: self })
    }
}

pub(super) struct RenderCell<'a> {
    cells: &'a RenderCells<'a>,
}

pub(super) enum GraphemeRead {
    Written(usize),
    NeedsSpace(usize),
    Unavailable,
}

impl RenderCell<'_> {
    #[inline]
    pub(super) fn raw(&self) -> PackedCell {
        let mut value: vt::Cell = 0;
        unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::RAW,
                from_mut(&mut value).cast(),
            );
        }
        PackedCell(value)
    }

    #[inline]
    pub(super) fn style(&self) -> Option<vt::Style> {
        let mut value = vt::Style::default();
        success(unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::STYLE,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }

    #[inline]
    pub(super) fn foreground(&self, fallback: vt::ColorRgb) -> vt::ColorRgb {
        let mut value = fallback;
        unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::FG_COLOR,
                from_mut(&mut value).cast(),
            );
        }
        value
    }

    #[inline]
    pub(super) fn background(&self) -> Option<vt::ColorRgb> {
        let mut value = vt::ColorRgb::default();
        success(unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::BG_COLOR,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value)
    }

    #[inline]
    pub(super) fn graphemes(&self, output: &mut [u8]) -> GraphemeRead {
        let mut buffer = vt::Buffer {
            ptr: output.as_mut_ptr(),
            cap: output.len(),
            len: 0,
        };
        // SAFETY: GRAPHEMES_UTF8 uses the Buffer's bounded writable slice.
        match unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::GRAPHEMES_UTF8,
                from_mut(&mut buffer).cast(),
            )
        } {
            vt::Result::SUCCESS if buffer.len <= output.len() => GraphemeRead::Written(buffer.len),
            vt::Result::OUT_OF_SPACE => GraphemeRead::NeedsSpace(buffer.len),
            _ => GraphemeRead::Unavailable,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub(super) struct PackedCell(vt::Cell);

impl PackedCell {
    /// # Safety
    /// `reference` must refer to the current, unmodified grid of a live terminal.
    pub(super) unsafe fn from_grid(reference: &vt::GridRef) -> Option<Self> {
        let mut value: vt::Cell = 0;
        success(unsafe { vt::ghostty_grid_ref_cell(reference, &mut value) })?;
        Some(Self(value))
    }

    #[inline]
    pub(super) fn codepoint(self) -> u32 {
        let mut value = 0u32;
        unsafe {
            vt::ghostty_cell_get(self.0, vt::CellData::CODEPOINT, from_mut(&mut value).cast())
        };
        value
    }

    #[inline]
    pub(super) fn width(self) -> vt::CellWide::Type {
        let mut value = vt::CellWide::NARROW;
        unsafe { vt::ghostty_cell_get(self.0, vt::CellData::WIDE, from_mut(&mut value).cast()) };
        value
    }

    #[inline]
    pub(super) fn has_styling(self) -> bool {
        let mut value = false;
        unsafe {
            vt::ghostty_cell_get(
                self.0,
                vt::CellData::HAS_STYLING,
                from_mut(&mut value).cast(),
            )
        };
        value
    }

    #[inline]
    pub(super) fn style_id(self) -> vt::StyleId {
        let mut value: vt::StyleId = 0;
        // SAFETY: The selector writes one GhosttyStyleId.
        unsafe {
            vt::ghostty_cell_get(self.0, vt::CellData::STYLE_ID, from_mut(&mut value).cast())
        };
        value
    }

    #[inline]
    pub(super) fn has_cluster(self) -> bool {
        self.content_tag() == vt::CellContentTag::CODEPOINT_GRAPHEME
    }

    pub(super) fn is_empty(self) -> bool {
        matches!(
            self.content_tag(),
            vt::CellContentTag::CODEPOINT | vt::CellContentTag::CODEPOINT_GRAPHEME
        ) && self.codepoint() == 0
            && self.width() == vt::CellWide::NARROW
    }

    pub(super) fn plain_padding_word() -> Option<Self> {
        let candidate = Self(0);
        (candidate.is_empty() && !candidate.has_styling() && !candidate.has_cluster())
            .then_some(candidate)
    }

    fn content_tag(self) -> vt::CellContentTag::Type {
        let mut value = vt::CellContentTag::CODEPOINT;
        unsafe {
            vt::ghostty_cell_get(
                self.0,
                vt::CellData::CONTENT_TAG,
                from_mut(&mut value).cast(),
            )
        };
        value
    }
}

pub(super) struct PackedRow(vt::Row);

#[repr(u32)]
enum RowFlag {
    Wrap = vt::RowData::WRAP,
    Styled = vt::RowData::STYLED,
    Grapheme = vt::RowData::GRAPHEME,
}

impl PackedRow {
    pub(super) fn has_sized_text(self) -> bool {
        // SAFETY: The raw row value came from the fixed Ghostty library.
        unsafe { vt::ghostty_row_has_sized_text(self.0) }
    }

    /// # Safety
    /// `reference` must refer to the current, unmodified grid of a live terminal.
    pub(super) unsafe fn from_grid(reference: &vt::GridRef) -> Option<Self> {
        let mut value: vt::Row = 0;
        success(unsafe { vt::ghostty_grid_ref_row(reference, &mut value) })?;
        Some(Self(value))
    }

    pub(super) fn wrap(&self) -> Option<bool> {
        self.flag(RowFlag::Wrap)
    }

    pub(super) fn styled(&self) -> Option<bool> {
        self.flag(RowFlag::Styled)
    }

    pub(super) fn grapheme(&self) -> Option<bool> {
        self.flag(RowFlag::Grapheme)
    }

    fn flag(&self, field: RowFlag) -> Option<bool> {
        let mut value = false;
        // SAFETY: RowFlag contains only the three boolean fields above.
        success(unsafe { vt::ghostty_row_get(self.0, field as _, from_mut(&mut value).cast()) })?;
        Some(value)
    }
}

pub(super) fn style_color(
    color: vt::StyleColor,
    palette: &[vt::ColorRgb; 256],
) -> Option<vt::ColorRgb> {
    // SAFETY: The style tag selects the active union member.
    match color.kind() {
        vt::StyleColorTag::RGB => Some(unsafe { color.value.rgb }),
        vt::StyleColorTag::PALETTE => Some(palette[usize::from(unsafe { color.value.palette })]),
        _ => None,
    }
}

fn success(result: vt::Result::Type) -> Option<()> {
    (result == vt::Result::SUCCESS).then_some(())
}
