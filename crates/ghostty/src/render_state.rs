use crate::{
    CellWidth, CursorShape, ImagePlacement, RenderColors, Rgb, Style, Terminal,
    images::RenderImages, style::display_rgb,
};
use anyhow::Result;
use libghostty_vt::{
    render,
    screen::{Cell as NativeCell, CellContentTag, CellWide, Row, cell},
    style,
    terminal::CursorStyle,
};
use std::{cell::RefCell, ops::RangeInclusive};

pub(crate) struct RenderState(RefCell<Handles>);

struct Handles {
    state: render::RenderState<'static>,
    rows: render::RowIterator<'static>,
    cells: render::CellIterator<'static>,
    images: RenderImages,
    overscan: Option<Overscan>,
}

impl RenderState {
    pub(super) fn new() -> Result<Self> {
        Ok(Self(RefCell::new(Handles {
            state: render::RenderState::new()?,
            rows: render::RowIterator::new()?,
            cells: render::CellIterator::new()?,
            images: RenderImages::default(),
            overscan: None,
        })))
    }
}

impl Terminal {
    /// Drop superseded image copies without materializing a viewport.
    pub fn trim_stale_render_images(&self) {
        if let Ok(mut render) = self.render.0.try_borrow_mut() {
            render.images.trim_stale(self);
        }
    }

    pub fn with_render_snapshot<T>(
        &self,
        request: Option<Overscan>,
        read: impl FnOnce(&mut RenderSnapshot<'_>) -> Option<T>,
    ) -> Option<T> {
        let mut handles = self.render.0.try_borrow_mut().ok()?;
        let Handles {
            state,
            rows,
            cells,
            images,
            overscan,
        } = &mut *handles;
        if *overscan != request {
            let requested = request.unwrap_or(Overscan { above: 0, below: 0 });
            state
                .set_overscan(render::Overscan {
                    above: requested.above,
                    below: requested.below,
                })
                .ok()?;
            *overscan = request;
        }
        let snapshot = state.update(&self.inner).ok()?;
        read(&mut RenderSnapshot {
            snapshot,
            rows,
            cells,
            images,
            terminal: self,
        })
    }

    pub fn plain_padding_word(&self) -> Option<PackedCell> {
        self.plain_cell
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    snapshot: render::Snapshot<'static, 'a>,
    rows: &'a mut render::RowIterator<'static>,
    cells: &'a mut render::CellIterator<'static>,
    images: &'a mut RenderImages,
    terminal: &'a Terminal,
}

impl RenderSnapshot<'_> {
    pub fn images(&mut self) -> Vec<ImagePlacement> {
        self.images
            .capture(&self.snapshot, self.terminal)
            .unwrap_or_default()
    }

    pub fn overscan(&self) -> Option<Overscan> {
        let render::Overscan { above, below } = self.snapshot.overscan().ok()?;
        Some(Overscan { above, below })
    }

    pub fn colors(&self) -> Option<RenderColors> {
        self.snapshot.colors().ok().map(RenderColors)
    }

    pub fn cursor(&self) -> Option<RenderCursor> {
        let cursor = self.snapshot.cursor().ok()?;
        Some(RenderCursor {
            position: cursor.viewport.map(|point| (point.x, point.y)),
            visible: cursor.visible,
            blinking: cursor.blinking,
            shape: match cursor.visual_style {
                CursorStyle::Bar => CursorShape::Beam,
                CursorStyle::Underline => CursorShape::Underline,
                _ => CursorShape::Block,
            },
        })
    }

    pub fn rows(&mut self) -> Option<RenderRows<'_>> {
        Some(RenderRows {
            iterator: self.rows.update(&self.snapshot).ok()?,
            cells: self.cells,
        })
    }
}

pub struct RenderRows<'a> {
    iterator: render::RowIteration<'static, 'a>,
    cells: &'a mut render::CellIterator<'static>,
}

impl RenderRows<'_> {
    #[inline]
    pub fn next_row(&mut self) -> Option<RenderRow<'_>> {
        Some(RenderRow {
            row: self.iterator.next()?,
            cells: self.cells,
        })
    }
}

pub struct RenderRow<'a> {
    row: &'a render::RowIteration<'static, 'a>,
    cells: &'a mut render::CellIterator<'static>,
}

impl<'a> RenderRow<'a> {
    #[inline]
    pub fn raw(&self) -> Option<PackedRow> {
        self.row.raw_row().ok().map(PackedRow)
    }

    #[inline]
    pub fn raw_cells(
        &self,
        cols: u16,
    ) -> Option<impl ExactSizeIterator<Item = PackedCell> + use<'a>> {
        let cells = self.row.cells_raw().ok()?;
        (cells.len() == usize::from(cols)).then_some(cells.map(PackedCell))
    }

    #[inline]
    pub fn raw_and_lazy_cells(
        &mut self,
        cols: u16,
    ) -> Option<(
        impl ExactSizeIterator<Item = PackedCell> + use<'a>,
        LazyRenderCells<'_, 'a>,
    )> {
        let cells = self.row.cells_raw().ok()?;
        (cells.len() == usize::from(cols)).then_some((
            cells.map(PackedCell),
            LazyRenderCells {
                state: LazyCellsState::Uninit {
                    row: self.row,
                    cells: self.cells,
                },
            },
        ))
    }

    #[inline]
    pub fn cells(&mut self) -> Option<RenderCells<'_>> {
        self.cells.update(self.row).ok().map(RenderCells)
    }

    #[inline]
    pub fn selection(&self) -> Option<RangeInclusive<u16>> {
        let range = self.row.selection().ok()??;
        Some(range.start_x..=range.end_x)
    }
}

enum LazyCellsState<'row, 'a> {
    Uninit {
        row: &'row render::RowIteration<'static, 'a>,
        cells: &'row mut render::CellIterator<'static>,
    },
    Ready(render::CellIteration<'static, 'row>),
    Empty,
}

pub struct LazyRenderCells<'row, 'a> {
    state: LazyCellsState<'row, 'a>,
}

impl LazyRenderCells<'_, '_> {
    #[inline]
    pub fn select(&mut self, col: u16) -> Option<RenderCell<'_>> {
        if matches!(self.state, LazyCellsState::Uninit { .. }) {
            let LazyCellsState::Uninit { row, cells } =
                std::mem::replace(&mut self.state, LazyCellsState::Empty)
            else {
                unreachable!()
            };
            let iter = cells.update(row).ok()?;
            self.state = LazyCellsState::Ready(iter);
        }
        let LazyCellsState::Ready(iter) = &mut self.state else {
            return None;
        };
        iter.select(col).ok()?;
        Some(RenderCell(iter))
    }
}

pub struct RenderCells<'a>(render::CellIteration<'static, 'a>);

impl RenderCells<'_> {
    #[inline]
    pub fn next_cell(&mut self) -> Option<RenderCell<'_>> {
        self.0.next().map(RenderCell)
    }

    #[inline]
    pub fn select(&mut self, col: u16) -> Option<RenderCell<'_>> {
        self.0.select(col).ok()?;
        Some(RenderCell(&self.0))
    }
}

pub struct RenderCell<'a>(&'a render::CellIteration<'static, 'a>);

impl RenderCell<'_> {
    #[inline]
    pub fn raw(&self) -> Option<PackedCell> {
        self.0.raw_cell().ok().map(PackedCell)
    }

    #[inline]
    pub fn style(&self) -> Option<Style> {
        self.0.style().ok().map(Style)
    }

    #[inline]
    pub fn foreground(&self, fallback: Rgb) -> Rgb {
        self.0
            .fg_color()
            .ok()
            .flatten()
            .map_or(fallback, display_rgb)
    }

    #[inline]
    pub fn background(&self) -> Option<Rgb> {
        self.0.bg_color().ok()?.map(display_rgb)
    }

    #[inline]
    pub fn graphemes(&self, output: &mut String) -> Option<()> {
        self.0.graphemes_utf8(output).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellContent {
    Codepoint(u32),
    Grapheme,
    Background(Option<Rgb>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DecodedCell {
    pub width: CellWidth,
    pub style_id: Option<StyleId>,
    pub content: CellContent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PackedCell(pub(crate) NativeCell);

impl PackedCell {
    #[inline]
    pub fn decode(self, colors: &RenderColors) -> Option<DecodedCell> {
        let (tag, wide, has_styling) = self
            .0
            .get_multi((cell::ContentTag, cell::Wide, cell::HasStyling))
            .ok()?;
        let width = match wide {
            CellWide::Wide => CellWidth::Wide,
            CellWide::SpacerHead => CellWidth::SpacerHead,
            CellWide::SpacerTail => CellWidth::SpacerTail,
            CellWide::Narrow => CellWidth::Narrow,
        };
        let style_id = if has_styling {
            self.0.style_id().ok().map(StyleId)
        } else {
            None
        };
        let content = match tag {
            CellContentTag::Codepoint => CellContent::Codepoint(self.codepoint()),
            CellContentTag::CodepointGrapheme => CellContent::Grapheme,
            CellContentTag::BgColorPalette => CellContent::Background(
                self.0
                    .bg_color_palette()
                    .ok()
                    .map(|index| colors.palette(index.0)),
            ),
            CellContentTag::BgColorRgb => {
                CellContent::Background(self.0.bg_color_rgb().ok().map(display_rgb))
            }
        };
        Some(DecodedCell {
            width,
            style_id,
            content,
        })
    }

    #[inline]
    pub fn codepoint(self) -> u32 {
        self.0.codepoint().map_or(0, u32::from)
    }

    #[inline]
    pub fn width(self) -> CellWidth {
        match self.0.wide() {
            Ok(CellWide::Wide) => CellWidth::Wide,
            Ok(CellWide::SpacerHead) => CellWidth::SpacerHead,
            Ok(CellWide::SpacerTail) => CellWidth::SpacerTail,
            _ => CellWidth::Narrow,
        }
    }

    #[inline]
    pub fn has_styling(self) -> bool {
        self.0.has_styling().unwrap_or(false)
    }

    #[inline]
    pub fn style_id(self) -> Option<StyleId> {
        self.has_styling()
            .then(|| self.0.style_id().ok().map(StyleId))
            .flatten()
    }

    #[inline]
    pub fn has_cluster(self) -> bool {
        matches!(self.0.content_tag(), Ok(CellContentTag::CodepointGrapheme))
    }

    pub fn is_empty(self) -> bool {
        matches!(
            self.0.content_tag(),
            Ok(CellContentTag::Codepoint | CellContentTag::CodepointGrapheme)
        ) && self.codepoint() == 0
            && self.width() == CellWidth::Narrow
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StyleId(style::Id);

pub struct PackedRow(Row);

impl PackedRow {
    pub fn has_sized_text(&self) -> bool {
        self.0.has_sized_text()
    }

    pub fn wrap(&self) -> Option<bool> {
        self.0.is_wrapped().ok()
    }
    pub fn styled(&self) -> Option<bool> {
        self.0.is_styled().ok()
    }
    pub fn grapheme(&self) -> Option<bool> {
        self.0.has_grapheme_cluster().ok()
    }
}
