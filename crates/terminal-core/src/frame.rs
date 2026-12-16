use super::{Screen, TerminalSession};
pub use laztty_ghostty::{
    CursorShape, Image, ImageLayer, ImagePlacement, Modes, Rgb, UnderlineStyle,
};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::ops::RangeInclusive;
use std::{sync::Arc, time::Instant};

pub const MAX_FRAME_IMAGE_BYTES: usize = 256 << 20;

impl TerminalSession {
    pub fn snapshot(&self) -> Frame {
        self.frame_with_overscan(false)
    }

    pub fn frame_with_overscan(&self, include_preceding: bool) -> Frame {
        self.frame_with_history(include_preceding).0
    }

    /// Read a frame and its coordinates captured together.
    /// A demand-mode read requests a viewport from the worker or uses the saved one.
    pub fn frame_with_history(&self, include_preceding: bool) -> (Frame, FrameHistory) {
        self.acknowledge_redraw();
        self.default_frame().with_history(include_preceding)
    }

    pub(crate) fn default_frame(&self) -> Arc<crate::worker::DisplayFrame> {
        if self.shared.frame_mode == crate::FrameMode::OnDemand {
            let shared = self.shared.clone();
            if let Ok(frame) = self.worker.try_query(move |screen| {
                let mut frame = crate::worker::DisplayFrame::capture(screen);
                shared.remember_view(&mut frame.frame, frame.history, frame.revision);
                Arc::new(frame)
            }) {
                return frame;
            }
        }
        self.cached_frame()
    }

    pub(crate) fn cached_frame(&self) -> Arc<crate::worker::DisplayFrame> {
        crate::worker::lock_or_recover(&self.shared.display)
            .cached
            .clone()
    }

    pub(crate) fn latest_display(&self) -> Arc<crate::worker::Display> {
        crate::worker::lock_or_recover(&self.shared.display)
            .status
            .clone()
    }
}

#[derive(Clone, Copy)]
pub struct FrameHistory {
    pub rows: u32,
    /// Held output can show older cells and has no live copy coordinate.
    pub screen_revision: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct PrecedingRow {
    pub cells: Vec<Cell>,
    pub selection: Vec<RangeInclusive<usize>>,
    /// A copy caret on this row, with a row index relative to the overscan.
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub selection: Vec<RangeInclusive<usize>>,
    pub cursor_fg: Rgb,
    pub cursor_bg: Rgb,
    pub cursor_border: Rgb,
    pub cols: u16,
    pub rows: u16,
    pub cells: Arc<Vec<Cell>>,
    /// The row just above the visible cells, when requested for pixel scrolling.
    pub preceding: Option<PrecedingRow>,
    pub cursor: Option<Cursor>,
    /// Active screen-space extra cursors from the Kitty multiple cursors protocol.
    pub extra_cursors: Vec<crate::ExtraCursor>,
    /// Visible insertion position, including when a TUI hides the cursor shape.
    pub input_position: Option<(u16, u16)>,
    pub title: String,
    pub user_vars: std::sync::Arc<crate::UserVars>,
    pub directory: Option<std::sync::Arc<str>>,
    pub progress: Option<crate::TerminalProgress>,
    pub scroll_offset: usize,
    /// Part of a history row displayed above the first whole viewport row.
    pub scroll_fraction: f64,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub modes: Modes,
    /// Candidate Orzma placements, back to front, projected against the same viewport as `cells`.
    pub webviews: Vec<crate::WebviewPlacement>,
    /// Image placements in back-to-front order within each image layer.
    pub images: Vec<ImagePlacement>,
    pub sized_text: Vec<SizedText>,
    /// When to capture another frame for an active graphics animation.
    pub next_image_frame: Option<Instant>,
}

impl Frame {
    /// Shared empty cell grid sentinel for zero-allocation swaps.
    pub fn empty_cells() -> Arc<Vec<Cell>> {
        static EMPTY: std::sync::OnceLock<Arc<Vec<Cell>>> = std::sync::OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(Vec::new())))
    }

    /// Remove owned ownership of this frame's cell grid without cloning when unique.
    pub fn take_cells(&mut self) -> Vec<Cell> {
        Arc::try_unwrap(std::mem::replace(&mut self.cells, Self::empty_cells()))
            .unwrap_or_else(|shared| (*shared).clone())
    }

    /// Borrow a mutable copy of the cell grid (copy-on-write when shared).
    pub fn cells_mut(&mut self) -> &mut Vec<Cell> {
        Arc::make_mut(&mut self.cells)
    }

    /// Remove the partial history row when there is no room to display it.
    pub fn omit_preceding(&mut self) -> bool {
        let removed = self.preceding.take().is_some();
        self.scroll_fraction = 0.;
        self.webviews
            .retain(|view| view.candidate(self.cols, self.rows, false));
        for block in &mut self.sized_text {
            block.clip_to([0, 0, i32::from(self.cols), i32::from(self.rows)]);
        }
        self.sized_text.retain(|block| !block.clips.is_empty());
        removed
    }
}

/// Text that occupies multiple terminal cells or uses a fractional font size.
/// Its full origin can be outside the viewport; clips are actual occupied cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SizedText {
    pub origin: [i32; 2],
    pub size: [u8; 2],
    pub fraction: [u8; 2],
    pub align: [u8; 2],
    pub text: String,
    pub clips: Vec<SizedTextClip>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizedTextClip {
    pub offset: [u8; 2],
    pub size: [u8; 2],
}

impl SizedText {
    /// The absolute rectangles of occupied cells in this frame.
    pub fn rectangles(&self) -> impl Iterator<Item = [i32; 4]> + '_ {
        self.clips.iter().map(|clip| {
            let x = self.origin[0] + i32::from(clip.offset[0]);
            let y = self.origin[1] + i32::from(clip.offset[1]);
            [
                x,
                y,
                x + i32::from(clip.size[0]),
                y + i32::from(clip.size[1]),
            ]
        })
    }

    pub fn contains(&self, col: u16, row: u16) -> bool {
        let [x, y] = [i32::from(col), i32::from(row)];
        self.rectangles()
            .any(|[left, top, right, bottom]| x >= left && x < right && y >= top && y < bottom)
    }

    pub fn spans(&self, cols: u16, rows: u16) -> impl Iterator<Item = RangeInclusive<usize>> + '_ {
        self.rectangles().flat_map(move |[x, y, right, bottom]| {
            let x = usize::try_from(x.max(0)).unwrap_or(0);
            let right = usize::try_from(right.max(0).min(i32::from(cols))).unwrap_or(0);
            (y.max(0)..bottom.min(i32::from(rows))).filter_map(move |row| {
                let base = usize::try_from(row).unwrap_or(0) * usize::from(cols);
                (x < right).then(|| base + x..=base + right - 1)
            })
        })
    }

    /// Restrict actual occupancy while preserving the glyph origin and scale.
    pub fn clip_to(&mut self, bounds: [i32; 4]) {
        self.clips.retain_mut(|clip| {
            let x = self.origin[0] + i32::from(clip.offset[0]);
            let y = self.origin[1] + i32::from(clip.offset[1]);
            let left = x.max(bounds[0]);
            let top = y.max(bounds[1]);
            let right = (x + i32::from(clip.size[0])).min(bounds[2]);
            let bottom = (y + i32::from(clip.size[1])).min(bounds[3]);
            if left >= right || top >= bottom {
                return false;
            }
            let (Ok(offset_x), Ok(offset_y)) = (
                u8::try_from(left - self.origin[0]),
                u8::try_from(top - self.origin[1]),
            ) else {
                return false;
            };
            let (Ok(width), Ok(height)) = (u8::try_from(right - left), u8::try_from(bottom - top))
            else {
                return false;
            };
            clip.offset = [offset_x, offset_y];
            clip.size = [width, height];
            true
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    /// UTF-8 glyph and combining marks. An empty string occupies a blank cell.
    pub text: SmolStr,
    pub fg: Rgb,
    pub bg: Rgb,
    pub default_background: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: Option<Underline>,
    pub strikeout: bool,
    /// Lead cell for a two-column glyph.
    pub wide: bool,
    pub wide_spacer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Underline {
    pub style: UnderlineStyle,
    pub color: Option<Rgb>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Cursor {
    pub blinking: bool,
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
}

impl Frame {
    /// Overlay uncommitted IME text on this snapshot only. Keep the clause on
    /// the cursor row, shifting it left when it reaches the right margin.
    pub fn show_preedit(&mut self, text: &str, caret_utf16: usize, background: Rgb) {
        self.show_preedit_clause(text, caret_utf16, None, background);
    }

    /// Anchor the candidate list to the active conversion clause. IME offsets are UTF-16 units.
    pub fn show_preedit_clause(
        &mut self,
        text: &str,
        caret_utf16: usize,
        target: Option<std::ops::Range<usize>>,
        background: Rgb,
    ) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;

        let Some((x, y)) = self.input_position else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let cols = usize::from(self.cols);
        let row = usize::from(y) * cols;
        let mut glyphs = text.graphemes(true);
        let width = glyphs.clone().map(|g| g.width().clamp(1, 2)).sum();
        let start = usize::from(x).min(cols.saturating_sub(width));
        let mut units = 0;
        if width > cols {
            let focus = target.clone().unwrap_or(caret_utf16..caret_utf16);
            let mut before = 0;
            let mut through = 0;
            let mut end = 0;
            for glyph in glyphs.clone() {
                if end >= focus.end {
                    break;
                }
                end += glyph.encode_utf16().count();
                through += glyph.width().clamp(1, 2);
                if end <= focus.start {
                    before = through;
                }
            }
            let mut skip = through.saturating_sub(cols).min(before);
            while skip > 0 {
                let Some(glyph) = glyphs.next() else { break };
                skip = skip.saturating_sub(glyph.width().clamp(1, 2));
                units += glyph.encode_utf16().count();
            }
        }
        let cells = Arc::make_mut(&mut self.cells);
        // Avoid drawing the left half of an underlying wide glyph over the overlay.
        if start > 0 && cells[row + start].wide_spacer {
            cells[row + start - 1].wide = false;
            cells[row + start - 1].text = SmolStr::default();
        }
        let mut col = start;
        let mut target_col = None;
        for glyph in glyphs {
            let width = glyph.width().clamp(1, 2);
            if col + width > cols {
                break;
            }
            let mut text = SmolStr::new(glyph);
            let end = units + glyph.encode_utf16().count();
            let selected = target
                .as_ref()
                .is_some_and(|range| units < range.end && range.start < end);
            if selected {
                target_col.get_or_insert(col);
            }
            for offset in 0..width {
                let cell = &mut cells[row + col + offset];
                cell.text = std::mem::take(&mut text);
                cell.wide = width == 2 && offset == 0;
                cell.wide_spacer = offset != 0;
                cell.fg = self.cursor_fg;
                cell.bg = background;
                cell.default_background = false;
                cell.bold = false;
                cell.italic = false;
                cell.underline = selected.then_some(Underline {
                    style: UnderlineStyle::Single,
                    color: None,
                });
                cell.strikeout = false;
            }
            col += width;
            units = end;
        }
        self.input_position = Some((target_col.unwrap_or(start) as u16, y));
        self.cursor = None;
    }
}

#[derive(Default)]
pub(crate) struct ConfiguredColors {
    pub(crate) ansi: [Option<Rgb>; 16],
    pub(crate) foreground: Option<Rgb>,
    pub(crate) background: Option<Rgb>,
    pub(crate) cursor: Option<Rgb>,
}

const ANSI: [u32; 16] = [
    0x17191d, 0xcd5555, 0x75b66e, 0xd5b86b, 0x648dd4, 0xb080c7, 0x67b7bc, 0xc5c8cc, 0x737780,
    0xf07878, 0x9ad794, 0xf5d78a, 0x92b6f2, 0xd8a6e4, 0x97dde0, 0xf3f4f6,
];

fn rgb(n: u32) -> Rgb {
    Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    }
}

impl ConfiguredColors {
    pub(crate) fn palette(&self, i: usize) -> Rgb {
        match i {
            0..16 => self.ansi[i].unwrap_or_else(|| rgb(ANSI[i])),
            16..232 => {
                let j = i - 16;
                let v = [0, 95, 135, 175, 215, 255];
                Rgb {
                    r: v[j / 36],
                    g: v[(j / 6) % 6],
                    b: v[j % 6],
                }
            }
            _ => {
                let v = (8 + (i - 232) * 10) as u8;
                Rgb { r: v, g: v, b: v }
            }
        }
    }

    pub(crate) fn foreground(&self) -> Rgb {
        self.foreground.unwrap_or_else(|| rgb(0xd8dbe1))
    }

    pub(crate) fn background(&self) -> Rgb {
        self.background.unwrap_or_else(|| rgb(0x14161a))
    }
}

impl Screen {
    pub(crate) fn frame_history(&self) -> FrameHistory {
        FrameHistory {
            rows: self.ghostty.native().history_rows(),
            screen_revision: self
                .ghostty
                .hold_deadline()
                .is_none()
                .then_some(self.revision),
        }
    }

    #[cfg(test)]
    pub(crate) fn frame(&self) -> Frame {
        self.frame_with_overscan(false)
    }

    pub(crate) fn frame_for_display(&mut self, include_preceding: bool) -> Frame {
        let next_image_frame = self.ghostty.tick_image_animation(Instant::now());
        let mut frame = self.frame_with_overscan_and_clear_hold(include_preceding, true);
        frame.next_image_frame = next_image_frame;
        frame
    }

    #[cfg(any(test, feature = "apc-fuzzing"))]
    pub(crate) fn frame_with_overscan(&self, include_preceding: bool) -> Frame {
        self.frame_with_overscan_and_clear_hold(include_preceding, false)
    }

    pub(crate) fn frame_with_overscan_and_clear_hold(
        &self,
        include_preceding: bool,
        use_held_clear: bool,
    ) -> Frame {
        self.ghostty
            .frame_with_overscan(self, include_preceding, use_held_clear)
            .unwrap_or_else(|| {
                let (cols, rows) = self.ghostty.native().grid_size();
                let default_fg = self.configured_colors.foreground();
                let default_bg = self.configured_colors.background();
                let cursor_bg = self.configured_colors.cursor.unwrap_or(default_fg);
                let blank = Cell {
                    text: SmolStr::default(),
                    fg: default_fg,
                    bg: default_bg,
                    default_background: true,
                    bold: false,
                    italic: false,
                    underline: None,
                    strikeout: false,
                    wide: false,
                    wide_spacer: false,
                };
                Frame {
                    selection: Vec::new(),
                    cursor_fg: self.cursor_foreground.unwrap_or(default_bg),
                    cursor_bg,
                    cursor_border: self.cursor_border.unwrap_or(cursor_bg),
                    cols,
                    rows,
                    cells: Arc::new(vec![blank; usize::from(cols) * usize::from(rows)]),
                    preceding: None,
                    cursor: None,
                    extra_cursors: Vec::new(),
                    input_position: None,
                    title: self.title.clone(),
                    user_vars: self.user_vars.clone(),
                    directory: self.directory.display.clone(),
                    progress: self.displayed_progress(),
                    scroll_offset: self.ghostty.scroll_offset(),
                    scroll_fraction: 0.0,
                    default_fg,
                    default_bg,
                    modes: self.ghostty.native().modes(),
                    webviews: Vec::new(),
                    images: Vec::new(),
                    sized_text: Vec::new(),
                    next_image_frame: None,
                }
            })
    }
}
