use crate::{
    CellWidth, CursorShape, ImagePlacement, RenderColors, Rgb, Style, Terminal, check,
    images::RenderImages, vt,
};
use anyhow::Result;
use std::ops::RangeInclusive;
use std::{
    cell::{RefCell, RefMut},
    ptr::{from_mut, from_ref, null, null_mut},
    slice,
};

/// Owns a render state and its reusable native iterators.
pub(super) struct RenderState(RefCell<Handles>);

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
        overscan: Option<Overscan>,
    ) -> Option<RenderSnapshot<'a>> {
        let mut handles = self.0.try_borrow_mut().ok()?;
        let requested = overscan.map(|value| (value.above, value.below));
        let overscan =
            overscan.map(|Overscan { above, below }| vt::RenderStateOverscan { above, below });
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
        let snapshot = RenderSnapshot { handles, terminal };
        // SAFETY: The pane lock serializes the live terminal; the snapshot
        // holds exclusive access to the destination render state.
        success(unsafe {
            vt::ghostty_render_state_update(snapshot.handles.state, terminal.raw())
        })?;
        Some(snapshot)
    }
}

impl Terminal {
    pub fn render_snapshot(&self, overscan: Option<Overscan>) -> Option<RenderSnapshot<'_>> {
        self.render.snapshot(self, overscan)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Overscan {
    pub above: u16,
    pub below: u16,
}

pub struct RenderCursor {
    pub position: Option<(u16, u16)>,
    pub visible: bool,
    pub blinking: bool,
    pub shape: CursorShape,
}

pub struct RenderSnapshot<'a> {
    handles: RefMut<'a, Handles>,
    terminal: &'a Terminal,
}

impl RenderSnapshot<'_> {
    pub fn images(&mut self) -> Vec<ImagePlacement> {
        let state = self.handles.state;
        // SAFETY: This snapshot keeps the render state and its terminal live
        // and excludes a concurrent update.
        unsafe { self.handles.images.capture(state, self.terminal) }.unwrap_or_default()
    }

    pub fn overscan(&self) -> Option<Overscan> {
        let mut value = vt::RenderStateOverscan::default();
        // SAFETY: OVERSCAN writes a RenderStateOverscan to initialized storage.
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::OVERSCAN,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(Overscan {
            above: value.above,
            below: value.below,
        })
    }

    pub fn colors(&self) -> Option<RenderColors> {
        let mut value = vt::sized!(vt::RenderStateColors);
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::COLORS,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(RenderColors(value))
    }

    pub fn cursor(&self) -> Option<RenderCursor> {
        let mut value = vt::sized!(vt::RenderStateCursor);
        success(unsafe {
            vt::ghostty_render_state_get(
                self.handles.state,
                vt::RenderStateData::CURSOR,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(RenderCursor {
            position: value
                .viewport_has_value
                .then_some((value.viewport_x, value.viewport_y)),
            visible: value.visible,
            blinking: value.blinking,
            shape: match value.visual_style {
                vt::CursorStyle::BAR => CursorShape::Beam,
                vt::CursorStyle::UNDERLINE => CursorShape::Underline,
                _ => CursorShape::Block,
            },
        })
    }

    pub fn rows(&mut self) -> Option<RenderRows<'_>> {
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

pub struct RenderRows<'a> {
    iterator: vt::RenderStateRowIterator,
    cells: &'a mut vt::RenderStateRowCells,
}

impl RenderRows<'_> {
    #[inline]
    pub fn next_row(&mut self) -> Option<RenderRow<'_>> {
        if !unsafe { vt::ghostty_render_state_row_iterator_next(self.iterator) } {
            return None;
        }
        Some(RenderRow {
            iterator: self.iterator,
            cells: &mut *self.cells,
        })
    }
}

pub struct RenderRow<'a> {
    iterator: vt::RenderStateRowIterator,
    cells: &'a mut vt::RenderStateRowCells,
}

impl<'a> RenderRow<'a> {
    #[inline]
    pub fn raw(&self) -> Option<PackedRow> {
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
    pub fn raw_cells(&self, cols: u16) -> Option<&'a [PackedCell]> {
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
    pub fn cells(&mut self) -> Option<RenderCells<'_>> {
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
    pub fn selection(&self) -> Option<RangeInclusive<u16>> {
        let mut value = vt::sized!(vt::RenderStateRowSelection);
        success(unsafe {
            vt::ghostty_render_state_row_get(
                self.iterator,
                vt::RenderStateRowData::SELECTION,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(value.start_x..=value.end_x)
    }
}

pub struct RenderCells<'a> {
    iterator: vt::RenderStateRowCells,
    _owner: &'a mut vt::RenderStateRowCells,
}

impl RenderCells<'_> {
    #[inline]
    pub fn next_cell(&mut self) -> Option<RenderCell<'_>> {
        unsafe { vt::ghostty_render_state_row_cells_next(self.iterator) }
            .then_some(RenderCell { cells: self })
    }

    #[inline]
    pub fn select(&mut self, col: u16) -> Option<RenderCell<'_>> {
        success(unsafe { vt::ghostty_render_state_row_cells_select(self.iterator, col) })?;
        Some(RenderCell { cells: self })
    }
}

pub struct RenderCell<'a> {
    cells: &'a RenderCells<'a>,
}

pub enum GraphemeRead {
    Written(usize),
    NeedsSpace(usize),
    Unavailable,
}

impl RenderCell<'_> {
    #[inline]
    pub fn raw(&self) -> PackedCell {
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
    pub fn style(&self) -> Option<Style> {
        let mut value = vt::Style::default();
        success(unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::STYLE,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(Style(value))
    }

    #[inline]
    pub fn foreground(&self, fallback: Rgb) -> Rgb {
        let mut value = fallback.native();
        unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::FG_COLOR,
                from_mut(&mut value).cast(),
            );
        }
        Rgb::from_native(value)
    }

    #[inline]
    pub fn background(&self) -> Option<Rgb> {
        let mut value = vt::ColorRgb::default();
        success(unsafe {
            vt::ghostty_render_state_row_cells_get(
                self.cells.iterator,
                vt::RenderStateRowCellsData::BG_COLOR,
                from_mut(&mut value).cast(),
            )
        })?;
        Some(Rgb::from_native(value))
    }

    #[inline]
    pub fn graphemes(&self, output: &mut [u8]) -> GraphemeRead {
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
pub struct PackedCell(vt::Cell);

impl PackedCell {
    /// # Safety
    /// `reference` must refer to the current, unmodified grid of a live terminal.
    pub(super) unsafe fn from_grid(reference: &vt::GridRef) -> Option<Self> {
        let mut value: vt::Cell = 0;
        success(unsafe { vt::ghostty_grid_ref_cell(reference, &mut value) })?;
        Some(Self(value))
    }

    #[inline]
    pub fn codepoint(self) -> u32 {
        let mut value = 0u32;
        unsafe {
            vt::ghostty_cell_get(self.0, vt::CellData::CODEPOINT, from_mut(&mut value).cast())
        };
        value
    }

    #[inline]
    pub fn width(self) -> CellWidth {
        let mut value = vt::CellWide::NARROW;
        unsafe { vt::ghostty_cell_get(self.0, vt::CellData::WIDE, from_mut(&mut value).cast()) };
        match value {
            vt::CellWide::WIDE => CellWidth::Wide,
            vt::CellWide::SPACER_HEAD => CellWidth::SpacerHead,
            vt::CellWide::SPACER_TAIL => CellWidth::SpacerTail,
            _ => CellWidth::Narrow,
        }
    }

    #[inline]
    pub fn has_styling(self) -> bool {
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
    pub fn style_id(self) -> u16 {
        let mut value: vt::StyleId = 0;
        // SAFETY: The selector writes one GhosttyStyleId.
        unsafe {
            vt::ghostty_cell_get(self.0, vt::CellData::STYLE_ID, from_mut(&mut value).cast())
        };
        value
    }

    #[inline]
    pub fn has_cluster(self) -> bool {
        self.content_tag() == vt::CellContentTag::CODEPOINT_GRAPHEME
    }

    pub fn is_empty(self) -> bool {
        matches!(
            self.content_tag(),
            vt::CellContentTag::CODEPOINT | vt::CellContentTag::CODEPOINT_GRAPHEME
        ) && self.codepoint() == 0
            && self.width() == CellWidth::Narrow
    }

    pub fn plain_padding_word() -> Option<Self> {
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

pub struct PackedRow(vt::Row);

#[repr(u32)]
enum RowFlag {
    Wrap = vt::RowData::WRAP,
    Styled = vt::RowData::STYLED,
    Grapheme = vt::RowData::GRAPHEME,
}

impl PackedRow {
    /// # Safety
    /// `reference` must refer to the current, unmodified grid of a live terminal.
    pub(super) unsafe fn from_grid(reference: &vt::GridRef) -> Option<Self> {
        let mut value: vt::Row = 0;
        success(unsafe { vt::ghostty_grid_ref_row(reference, &mut value) })?;
        Some(Self(value))
    }

    pub fn wrap(&self) -> Option<bool> {
        self.flag(RowFlag::Wrap)
    }

    pub fn styled(&self) -> Option<bool> {
        self.flag(RowFlag::Styled)
    }

    pub fn grapheme(&self) -> Option<bool> {
        self.flag(RowFlag::Grapheme)
    }

    fn flag(&self, field: RowFlag) -> Option<bool> {
        let mut value = false;
        // SAFETY: RowFlag contains only the three boolean fields above.
        success(unsafe { vt::ghostty_row_get(self.0, field as _, from_mut(&mut value).cast()) })?;
        Some(value)
    }
}

fn success(result: vt::Result::Type) -> Option<()> {
    (result == vt::Result::SUCCESS).then_some(())
}
