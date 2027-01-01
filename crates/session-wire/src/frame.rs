mod bounds;
mod cell_delta;
mod cells;
mod images;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{delta as test_delta, frame as test_frame, read_test_view, write_test_view};
mod receive;
mod text_sizing;

use anyhow::{Context, Result, ensure};
use bounds::{BoundedText, BoundedVec};
use cell_delta::CellDelta;
use cells::CellTable;
use images::FrameImages;
pub use images::{
    DetachedImages, ImageBody, ImageId, ImageStore, WireImageKey, WireImageMetaCache,
    WireImagePixelCache, WireImageSent,
};
use laztty_display::{
    Cell, Cursor, ExtraCursor, Frame, MAX_EXTRA_CURSORS, Modes, PrecedingRow, Rgb,
    TerminalProgress, WebviewPlacement,
};
pub use receive::ReceivedCells;
use serde::{Deserialize, Serialize};
use std::{
    mem::size_of,
    ops::RangeInclusive,
    sync::Arc,
    time::{Duration, Instant},
};

pub const MAX_FRAME_CELLS: usize = 1_000_000;
pub const MAX_FRAME_TEXT_BYTES: usize = 16 << 20;
/// Extra retained cell buffers for one attachment on each end of the connection.
pub const CELL_CACHE_BYTES: usize = 8 << 20;
const MAX_SELECTION_RANGES: usize = 32_767;
const MAX_TITLE_BYTES: usize = 1 << 20;
const MAX_WEBVIEW_PLACEMENTS: usize = 12;
type WireUserVars = BoundedVec<
    (
        BoundedText<{ laztty_display::UserVars::MAX_NAME }>,
        BoundedText<{ laztty_display::UserVars::MAX_VALUE }>,
    ),
    { laztty_display::UserVars::MAX_KEYS },
>;
type Selection = BoundedVec<[u32; 2], MAX_SELECTION_RANGES>;

/// One pane's presentation state, independent of the host's native handles and clock.
#[derive(Serialize, Deserialize)]
pub struct WireFrame {
    cols: u16,
    rows: u16,
    selection: Selection,
    preceding_selection: Option<Selection>,
    cursor_fg: Rgb,
    cursor_bg: Rgb,
    cursor_border: Rgb,
    cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra_cursors: Option<BoundedVec<ExtraCursor, MAX_EXTRA_CURSORS>>,
    input_position: Option<(u16, u16)>,
    title: BoundedText<MAX_TITLE_BYTES>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_vars: Option<WireUserVars>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<TerminalProgress>,
    directory: Option<BoundedText<MAX_TITLE_BYTES>>,
    scroll_offset: u32,
    scroll_fraction: f64,
    default_fg: Rgb,
    default_bg: Rgb,
    modes: Modes,
    webviews: BoundedVec<WebviewPlacement, MAX_WEBVIEW_PLACEMENTS>,
    cells: CellTable,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cell_delta: Option<CellDelta>,
    // The receiver mirrors which panes fit the sender's finite cache.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_cells: bool,
    #[serde(skip)]
    applied_cells: Option<Arc<AppliedCells>>,
    images: FrameImages,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sized_text: Option<text_sizing::SizedTextList>,
    next_image_delay_ns: Option<u64>,
}

pub struct EncodedCells {
    cols: u16,
    rows: u16,
    viewport: Arc<Vec<Cell>>,
    preceding: Option<Vec<Cell>>,
    table: Option<CellTable>,
    text_bytes: usize,
    pub retained_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellEpoch {
    pub revision: u64,
    pub layout: u64,
    pub tab: usize,
    pub grid: (u16, u16),
}

struct AppliedCells {
    row_delta: Option<Arc<laztty_display::RowDelta>>,
    grid: (u16, u16),
    viewport: Arc<Vec<Cell>>,
    preceding: Option<Vec<Cell>>,
    text_bytes: usize,
    retained_bytes: usize,
}

impl EncodedCells {
    #[cfg(test)]
    fn viewport_for_test(&self) -> &[Cell] {
        &self.viewport
    }

    fn matches(&self, frame: &Frame) -> bool {
        (self.cols, self.rows) == (frame.cols, frame.rows)
            && self.preceding.as_ref() == frame.preceding.as_ref().map(|row| &row.cells)
            && (Arc::ptr_eq(&self.viewport, &frame.cells) || *self.viewport == *frame.cells)
    }
}

/// A previously validated table for the cells of the scene's matching pane.
pub struct DecodedCells {
    table: CellTable,
    pub retained_bytes: usize,
}

impl WireFrame {
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_frame(frame: &Frame, remaining_images: &mut usize) -> Result<Self> {
        Self::encode(frame, remaining_images, None)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn encode(
        frame: &Frame,
        remaining_images: &mut usize,
        previous: Option<&EncodedCells>,
    ) -> Result<Self> {
        let mut unused = Vec::new();
        Self::encode_with_cache(frame, remaining_images, previous, None, &mut unused)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn encode_with_cache(
        frame: &Frame,
        remaining_images: &mut usize,
        previous: Option<&EncodedCells>,
        image_cache: Option<&WireImageMetaCache>,
        sent_images: &mut Vec<WireImageSent>,
    ) -> Result<Self> {
        Self::encode_for_view(
            frame,
            remaining_images,
            previous,
            image_cache,
            sent_images,
            None,
        )
    }

    pub fn encode_for_view(
        frame: &Frame,
        remaining_images: &mut usize,
        previous: Option<&EncodedCells>,
        image_cache: Option<&WireImageMetaCache>,
        sent_images: &mut Vec<WireImageSent>,
        base_revision: Option<u64>,
    ) -> Result<Self> {
        let (viewport_count, total_count) =
            grid_lengths(frame.cols, frame.rows, frame.preceding.is_some())?;
        let preceding = frame.preceding.as_ref();
        ensure!(
            frame.cells.len() == viewport_count
                && preceding.is_none_or(|row| row.cells.len() == usize::from(frame.cols)),
            "terminal frame cells do not match its dimensions"
        );
        ensure!(
            frame.title.len() <= MAX_TITLE_BYTES
                && frame
                    .directory
                    .as_ref()
                    .is_none_or(|dir| dir.len() <= MAX_TITLE_BYTES),
            "terminal title or directory exceeds wire limit"
        );
        let next_image_delay_ns = frame.next_image_frame.map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64
        });
        validate_view(
            frame.cols,
            frame.rows,
            frame.cursor,
            frame.input_position,
            frame.scroll_fraction,
            &frame.webviews,
        )?;
        validate_progress(frame.progress)?;
        validate_extra_cursors(frame.cols, frame.rows, &frame.extra_cursors)?;
        let delta = match previous.zip(base_revision) {
            Some((previous, base)) => CellDelta::encode(frame, previous, base)?,
            None => None,
        };
        let (cell_delta, cells) = if let Some((delta, cells)) = delta {
            (Some(delta), cells)
        } else {
            let cached = previous
                .filter(|entry| entry.matches(frame))
                .and_then(|entry| entry.table.as_ref());
            let cells = match cached {
                Some(table) => table.clone(),
                None => CellTable::encode(
                    frame
                        .cells
                        .iter()
                        .chain(preceding.into_iter().flat_map(|row| &row.cells)),
                    total_count,
                )?,
            };
            (None, cells)
        };
        Ok(Self {
            cols: frame.cols,
            rows: frame.rows,
            selection: encode_selection(&frame.selection, viewport_count)?,
            preceding_selection: preceding
                .map(|row| encode_selection(&row.selection, usize::from(frame.cols)))
                .transpose()?,
            cursor_fg: frame.cursor_fg,
            cursor_bg: frame.cursor_bg,
            cursor_border: frame.cursor_border,
            cursor: frame.cursor,
            extra_cursors: (!frame.extra_cursors.is_empty())
                .then(|| BoundedVec(frame.extra_cursors.clone())),
            input_position: frame.input_position,
            title: BoundedText(frame.title.clone()),
            user_vars: (!frame.user_vars.is_empty()).then(|| {
                BoundedVec(
                    frame
                        .user_vars
                        .iter()
                        .map(|(k, v)| (BoundedText(k.clone()), BoundedText(v.clone())))
                        .collect(),
                )
            }),
            progress: frame.progress,
            directory: frame
                .directory
                .as_ref()
                .map(|dir| BoundedText(dir.to_string())),
            scroll_offset: frame
                .scroll_offset
                .try_into()
                .context("terminal scroll offset exceeds wire limit")?,
            scroll_fraction: frame.scroll_fraction,
            default_fg: frame.default_fg,
            default_bg: frame.default_bg,
            modes: frame.modes,
            webviews: BoundedVec(frame.webviews.clone()),
            cells,
            cell_delta,
            cache_cells: false,
            applied_cells: None,
            images: FrameImages::encode(&frame.images, remaining_images, image_cache, sent_images)?,
            sized_text: text_sizing::encode(
                &frame.sized_text,
                frame.cols,
                frame.rows,
                preceding.is_some(),
            )?,
            next_image_delay_ns,
        })
    }

    pub fn cache_encoded_cells(
        &self,
        frame: Frame,
        previous: Option<EncodedCells>,
        remaining: &mut usize,
    ) -> Option<EncodedCells> {
        let entry = match previous {
            Some(entry)
                if self.cell_delta.as_ref().is_some_and(CellDelta::unchanged)
                    || entry
                        .table
                        .as_ref()
                        .is_some_and(|table| self.cells.shares_runs(table)) =>
            {
                entry
            }
            _ => {
                let preceding = frame.preceding.map(|row| row.cells);
                let table = self.cell_delta.is_none().then(|| self.cells.clone());
                // Decoding a full frame reserves the viewport and its preceding
                // row together. Splitting the row out leaves that extra
                // viewport capacity on the receiver, including on later patches
                // that share its viewport. Count enough for both peers.
                let viewport_capacity = frame
                    .cells
                    .capacity()
                    .max(frame.cells.len() + preceding.as_ref().map_or(0, Vec::len));
                let text_bytes = self.cell_text_bytes();
                let retained_bytes = table.as_ref().map_or(0, CellTable::retained_bytes)
                    + cell_storage(viewport_capacity, preceding.as_ref(), text_bytes);
                EncodedCells {
                    cols: frame.cols,
                    rows: frame.rows,
                    viewport: Arc::clone(&frame.cells),
                    preceding,
                    table,
                    text_bytes,
                    retained_bytes,
                }
            }
        };
        *remaining = remaining.checked_sub(entry.retained_bytes)?;
        Some(entry)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn shares_encoded_cells(&self, other: &Self) -> bool {
        self.cells.shares_runs(&other.cells)
    }

    pub fn touch_cached_images(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        self.images.touch_cached(cache)
    }

    pub fn commit_uncached_images(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        self.images.commit_uncached(cache)
    }

    #[cfg(test)]
    fn resolve_image_cache(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        self.images.resolve_cache(cache)
    }

    /// Animated frames retain their inline, ordered delivery.
    pub fn separate_images(&mut self, store: &mut ImageStore) {
        if self.next_image_delay_ns.is_none() {
            self.images.separate(store);
        }
    }
    pub fn take_separate_images(
        &mut self,
        remaining: &mut usize,
    ) -> Result<Option<DetachedImages>> {
        if self.next_image_delay_ns.is_some() {
            return Ok(None);
        }
        self.images.take_separate(remaining)
    }

    pub fn image_byte_count(&self) -> usize {
        self.images.byte_count()
    }

    pub fn omit_images(&mut self) {
        self.images.clear();
        self.next_image_delay_ns = None;
    }

    /// Includes the preceding row because it is allocated by the recipient as well.
    pub fn cell_count(&self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
            + usize::from(self.cols) * usize::from(self.preceding_selection.is_some())
    }

    fn cell_text_bytes(&self) -> usize {
        self.cell_delta.as_ref().map_or_else(
            || self.cells.text_byte_count(),
            |delta| delta.text_bytes as usize,
        )
    }

    /// Includes inherited cells, not just the changed rows on the wire.
    pub fn text_byte_count(&self) -> usize {
        self.cell_text_bytes()
            .saturating_add(text_sizing::text_byte_count(self.sized_text.as_ref()))
    }

    fn apply_cells(&self, previous: Option<&AppliedCells>) -> Result<AppliedCells> {
        let preceding = self.preceding_selection.is_some();
        let (viewport_count, total_count) = grid_lengths(self.cols, self.rows, preceding)?;
        ensure!(
            self.text_byte_count() <= MAX_FRAME_TEXT_BYTES,
            "terminal frame exceeds text limit"
        );
        if let Some(delta) = &self.cell_delta {
            return delta.apply(
                &self.cells,
                previous.context("missing terminal cell delta base")?,
                self.cols,
                self.rows,
                preceding,
            );
        }
        let mut cells = self.cells.decode(total_count)?;
        let preceding = preceding.then(|| cells.split_off(viewport_count));
        let text_bytes = self.cell_text_bytes();
        let retained_bytes = cell_storage(cells.capacity(), preceding.as_ref(), text_bytes);
        Ok(AppliedCells {
            row_delta: None,
            grid: (self.cols, self.rows),
            viewport: Arc::new(cells),
            preceding,
            text_bytes,
            retained_bytes,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn into_frame(self) -> Result<Frame> {
        self.decode(None, &mut 0).map(|(frame, _, _)| frame)
    }

    pub fn decode(
        self,
        previous: Option<(&Frame, &DecodedCells)>,
        remaining: &mut usize,
    ) -> Result<(Frame, Option<DecodedCells>, bool)> {
        let (viewport_count, total_count) =
            grid_lengths(self.cols, self.rows, self.preceding_selection.is_some())?;
        validate_view(
            self.cols,
            self.rows,
            self.cursor,
            self.input_position,
            self.scroll_fraction,
            &self.webviews.0,
        )?;
        validate_progress(self.progress)?;
        text_sizing::validate(
            self.sized_text.as_ref(),
            self.cols,
            self.rows,
            self.preceding_selection.is_some(),
        )?;
        ensure!(
            self.text_byte_count() <= MAX_FRAME_TEXT_BYTES,
            "terminal frame exceeds text limit"
        );
        let extra_cursors = self
            .extra_cursors
            .map_or_else(Vec::new, |cursors| cursors.0);
        validate_extra_cursors(self.cols, self.rows, &extra_cursors)?;
        let selection = decode_selection(self.selection, viewport_count)?;
        let preceding_selection = self
            .preceding_selection
            .map(|ranges| decode_selection(ranges, usize::from(self.cols)))
            .transpose()?;
        let next_image_frame = self
            .next_image_delay_ns
            .map(|delay| {
                Instant::now()
                    .checked_add(Duration::from_nanos(delay))
                    .context("invalid image animation delay")
            })
            .transpose()?;
        let sized_text = text_sizing::decode(self.sized_text);
        let images = self.images.decode()?;
        let applied = self.applied_cells;
        ensure!(
            self.cell_delta.is_none() || applied.is_some(),
            "unresolved terminal cell delta"
        );
        let previous = previous.filter(|(frame, cached)| {
            applied.is_none()
                && (self.cols, self.rows) == (frame.cols, frame.rows)
                && preceding_selection.is_some() == frame.preceding.is_some()
                && self.cells == cached.table
        });
        let (cells, preceding_cells) = match applied.as_ref() {
            Some(cells) => (
                Arc::clone(&cells.viewport),
                cells.preceding.clone().unwrap_or_default(),
            ),
            None if previous.is_some() => (Frame::empty_cells(), Vec::new()),
            None => {
                let mut cells = self.cells.decode(total_count)?;
                let preceding_cells = if preceding_selection.is_some() {
                    cells.split_off(viewport_count)
                } else {
                    Vec::new()
                };
                (Arc::new(cells), preceding_cells)
            }
        };
        let preceding = preceding_selection.map(|selection| PrecedingRow {
            cursor: None,
            cells: preceding_cells,
            selection,
        });
        let frame = Frame {
            row_delta: applied.as_ref().and_then(|c| c.row_delta.clone()),
            selection,
            cursor_fg: self.cursor_fg,
            cursor_bg: self.cursor_bg,
            cursor_border: self.cursor_border,
            cols: self.cols,
            rows: self.rows,
            cells,
            preceding,
            cursor: self.cursor,
            extra_cursors,
            input_position: self.input_position,
            title: self.title.0,
            user_vars: Arc::new(
                laztty_display::UserVars::from_entries(
                    self.user_vars
                        .into_iter()
                        .flat_map(|items| items.0)
                        .map(|(k, v)| (k.0, v.0)),
                )
                .context("invalid pane user variables")?,
            ),
            progress: self.progress,
            directory: self.directory.map(|dir| Arc::from(dir.0)),
            scroll_offset: self.scroll_offset as usize,
            scroll_fraction: self.scroll_fraction,
            default_fg: self.default_fg,
            default_bg: self.default_bg,
            modes: self.modes,
            webviews: self.webviews.0,
            images,
            sized_text,
            next_image_frame,
        };
        if applied.is_some() {
            return Ok((frame, None, false));
        }
        let cached = match previous {
            Some((_, cached)) => DecodedCells {
                table: cached.table.clone(),
                retained_bytes: cached.retained_bytes,
            },
            None => DecodedCells {
                retained_bytes: if *remaining == 0 {
                    0
                } else {
                    self.cells.retained_bytes()
                },
                table: self.cells,
            },
        };
        let cache = remaining
            .checked_sub(cached.retained_bytes)
            .and_then(|left| {
                if *remaining == 0 {
                    return None;
                }
                *remaining = left;
                Some(cached)
            });
        Ok((frame, cache, previous.is_some()))
    }
}

fn cell_storage(
    viewport_capacity: usize,
    preceding: Option<&Vec<Cell>>,
    text_bytes: usize,
) -> usize {
    // Validated text bytes bound heap glyph storage on either peer without
    // scanning all cells just to distinguish inline, static and heap strings.
    (viewport_capacity + preceding.map_or(0, Vec::capacity)) * size_of::<Cell>() + text_bytes
}

pub fn validate_progress(progress: Option<TerminalProgress>) -> Result<()> {
    ensure!(
        progress.is_none_or(|progress| progress.percent.is_none_or(|percent| percent <= 100)),
        "invalid terminal progress percentage"
    );
    Ok(())
}

fn validate_extra_cursors(cols: u16, rows: u16, cursors: &[ExtraCursor]) -> Result<()> {
    ensure!(
        cursors.len() <= MAX_EXTRA_CURSORS
            && cursors
                .iter()
                .all(|cursor| cursor.col < cols && cursor.row < rows),
        "terminal frame has an out-of-grid extra cursor"
    );
    Ok(())
}

fn grid_lengths(cols: u16, rows: u16, preceding: bool) -> Result<(usize, usize)> {
    let viewport = usize::from(cols) * usize::from(rows);
    let total = viewport + usize::from(cols) * usize::from(preceding);
    ensure!(
        viewport > 0 && total <= MAX_FRAME_CELLS,
        "invalid terminal frame dimensions"
    );
    Ok((viewport, total))
}

fn validate_view(
    cols: u16,
    rows: u16,
    cursor: Option<Cursor>,
    input_position: Option<(u16, u16)>,
    scroll_fraction: f64,
    webviews: &[WebviewPlacement],
) -> Result<()> {
    ensure!(
        cursor.is_none_or(|cursor| cursor.col < cols && cursor.row < rows)
            && input_position.is_none_or(|(col, row)| col < cols && row < rows),
        "terminal frame has an out-of-grid cursor"
    );
    ensure!(
        (0.0..1.0).contains(&scroll_fraction),
        "invalid terminal scroll fraction"
    );
    ensure!(
        webviews.len() <= MAX_WEBVIEW_PLACEMENTS
            && webviews.iter().all(|view| {
                laztty_display::InlineTicket::parse(view.id.as_bytes()).is_some()
                    && view.candidate(cols, rows, scroll_fraction > 0.)
                    && view.cols != 0
                    && view.rows != 0
            }),
        "invalid terminal WebView placements"
    );
    Ok(())
}

fn encode_selection(ranges: &[RangeInclusive<usize>], cells: usize) -> Result<Selection> {
    ensure!(
        ranges.len() <= MAX_SELECTION_RANGES,
        "terminal selection range limit exceeded"
    );
    validate_selection(
        ranges.iter().map(|range| (*range.start(), *range.end())),
        cells,
    )?;
    Ok(BoundedVec(
        ranges
            .iter()
            .map(|range| [*range.start() as u32, *range.end() as u32])
            .collect(),
    ))
}

fn decode_selection(ranges: Selection, cells: usize) -> Result<Vec<RangeInclusive<usize>>> {
    validate_selection(
        ranges
            .0
            .iter()
            .map(|&[start, end]| (start as usize, end as usize)),
        cells,
    )?;
    Ok(ranges
        .0
        .into_iter()
        .map(|[start, end]| start as usize..=end as usize)
        .collect())
}

fn validate_selection(ranges: impl Iterator<Item = (usize, usize)>, cells: usize) -> Result<()> {
    let mut next_start = 0;
    for (start, end) in ranges {
        ensure!(
            next_start <= start && start <= end && end < cells,
            "invalid terminal selection range"
        );
        next_start = end + 1;
    }
    Ok(())
}
