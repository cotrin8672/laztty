use super::{Screen, TerminalSession};
use serde::{Deserialize, Serialize};
use std::ops::{Mul, RangeInclusive};
use std::{
    sync::{Arc, MutexGuard},
    time::Instant,
};

impl TerminalSession {
    pub fn snapshot(&self) -> Frame {
        self.frame_with_overscan(false)
    }

    pub fn frame_with_overscan(&self, include_preceding: bool) -> Frame {
        self.display_screen().frame_for_display(include_preceding)
    }

    /// Read the display and its history state under the same lock.
    pub fn frame_with_history(&self, include_preceding: bool) -> (Frame, FrameHistory) {
        let mut screen = self.display_screen();
        let frame = screen.frame_for_display(include_preceding);
        (frame, screen.frame_history())
    }

    pub(crate) fn display_screen(&self) -> MutexGuard<'_, Screen> {
        self.acknowledge_redraw();
        self.shared.screen.lock().unwrap()
    }
}

pub struct FrameHistory {
    pub rows: u32,
    /// Held output can show older cells and has no live copy coordinate.
    pub screen_revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Mul<f32> for Rgb {
    type Output = Self;

    fn mul(self, scale: f32) -> Self {
        let channel = |value| (f32::from(value) * scale).clamp(0.0, 255.0) as u8;
        Self {
            r: channel(self.r),
            g: channel(self.g),
            b: channel(self.b),
        }
    }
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
    pub cells: Vec<Cell>,
    /// The row just above the visible cells, when requested for pixel scrolling.
    pub preceding: Option<PrecedingRow>,
    pub cursor: Option<Cursor>,
    /// Visible insertion position, including when a TUI hides the cursor shape.
    pub input_position: Option<(u16, u16)>,
    pub title: String,
    pub user_vars: std::sync::Arc<crate::UserVars>,
    pub directory: Option<std::sync::Arc<str>>,
    pub progress: Option<crate::TerminalProgress>,
    /// Results anchored to the command starts visible in this frame.
    pub command_results: Vec<CommandResultMark>,
    pub scroll_offset: usize,
    /// Part of a history row displayed above the first whole viewport row.
    pub scroll_fraction: f64,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub modes: Modes,
    /// Placement projected against the same grid and scroll offset as `cells`.
    pub inline_anchor: Option<crate::InlineAnchor>,
    /// Visible Orzma placements, back to front, projected against the same viewport as `cells`.
    pub webviews: Vec<crate::WebviewPlacement>,
    /// Image placements in back-to-front order within each image layer.
    pub images: Vec<ImagePlacement>,
    pub sized_text: Vec<SizedText>,
    /// When to capture another frame for an active graphics animation.
    pub next_image_frame: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResultMark {
    /// Left edge of the pane. Composed frames offset this by the pane's origin.
    pub col: u16,
    /// Display row, with -1 for the preceding overscan row when present.
    pub row: i32,
    pub exit_code: i32,
}

impl Frame {
    /// Remove the partial history row when there is no room to display it.
    pub fn omit_preceding(&mut self) -> bool {
        let removed = self.preceding.take().is_some();
        self.scroll_fraction = 0.;
        self.command_results.retain(|mark| mark.row >= 0);
        self.webviews
            .retain(|view| view.row + i32::from(view.rows) > 0);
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
            let x = x.max(0) as usize;
            let right = right.max(0).min(i32::from(cols)) as usize;
            (y.max(0)..bottom.min(i32::from(rows))).filter_map(move |row| {
                let base = row as usize * usize::from(cols);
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
            clip.offset = [(left - self.origin[0]) as u8, (top - self.origin[1]) as u8];
            clip.size = [(right - left) as u8, (bottom - top) as u8];
            true
        });
    }
}

#[derive(Clone, Debug)]
pub struct Image {
    pub id: u32,
    /// A globally unique generation of this image's contents from Ghostty.
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Packed rows of straight RGBA pixels, starting at the top left.
    pub rgba: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
}

#[derive(Clone, Debug)]
pub struct ImagePlacement {
    pub image: Image,
    pub layer: ImageLayer,
    pub z: i32,
    /// Top-left cell relative to the viewport. An image may start offscreen.
    pub col: i32,
    pub row: i32,
    /// X/Y offset from that cell's origin in physical pixels.
    pub offset: [u32; 2],
    /// Destination width and height in physical pixels.
    pub size: [u32; 2],
    /// Source x, y, width and height in image pixels.
    pub source: [u32; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    /// UTF-8 glyph and combining marks. An empty string occupies a blank cell.
    pub text: String,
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
pub enum UnderlineStyle {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Underline {
    pub style: UnderlineStyle,
    pub color: Option<Rgb>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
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
        // Avoid drawing the left half of an underlying wide glyph over the overlay.
        if start > 0 && self.cells[row + start].wide_spacer {
            self.cells[row + start - 1].wide = false;
            self.cells[row + start - 1].text.clear();
        }
        let mut col = start;
        let mut target_col = None;
        for glyph in glyphs {
            let width = glyph.width().clamp(1, 2);
            if col + width > cols {
                break;
            }
            let end = units + glyph.encode_utf16().count();
            let selected = target
                .as_ref()
                .is_some_and(|range| units < range.end && range.start < end);
            if selected {
                target_col.get_or_insert(col);
            }
            for offset in 0..width {
                let cell = &mut self.cells[row + col + offset];
                cell.text.clear();
                if offset == 0 {
                    cell.text.push_str(glyph);
                }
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

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
    pub alternate_scroll: bool,
    pub focus_reporting: bool,
    pub mouse_reporting: bool,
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
            rows: self.ghostty.history_rows(),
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
        let mut frame = self.frame_with_overscan(include_preceding);
        frame.next_image_frame = next_image_frame;
        frame
    }

    pub(crate) fn frame_with_overscan(&self, include_preceding: bool) -> Frame {
        self.ghostty
            .frame_with_overscan(self, include_preceding)
            .unwrap_or_else(|| {
                let (cols, rows) = self.ghostty.grid_size();
                let default_fg = self.configured_colors.foreground();
                let default_bg = self.configured_colors.background();
                let cursor_bg = self.configured_colors.cursor.unwrap_or(default_fg);
                let blank = Cell {
                    text: String::new(),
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
                    cells: vec![blank; usize::from(cols) * usize::from(rows)],
                    preceding: None,
                    cursor: None,
                    input_position: None,
                    title: self.title.clone(),
                    user_vars: self.user_vars.clone(),
                    directory: self.directory.display.clone(),
                    progress: self.displayed_progress(),
                    command_results: Vec::new(),
                    scroll_offset: self.ghostty.scroll_offset(),
                    scroll_fraction: 0.0,
                    default_fg,
                    default_bg,
                    modes: self.ghostty.modes(),
                    inline_anchor: None,
                    webviews: Vec::new(),
                    images: Vec::new(),
                    sized_text: Vec::new(),
                    next_image_frame: None,
                }
            })
    }
}
