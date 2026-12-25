use super::{Screen, TerminalSession};
pub use laztty_display::{
    Cell, Cursor, CursorShape, Frame, Image, ImageLayer, ImagePlacement, MAX_FRAME_IMAGE_BYTES,
    Modes, PrecedingRow, Rgb, SizedText, SizedTextClip, Underline, UnderlineStyle,
};
use std::{sync::Arc, time::Instant};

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

#[derive(Default)]
pub(crate) struct ConfiguredColors {
    pub(crate) ansi: [Option<Rgb>; 16],
    pub(crate) foreground: Option<Rgb>,
    pub(crate) background: Option<Rgb>,
    pub(crate) cursor: Option<Rgb>,
    /// Interpolate indices 16–255 from the 16 colors instead of xterm's cube.
    pub(crate) generate_extended: bool,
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
    /// All 256 palette entries handed to the terminal.
    pub(crate) fn palette_table(&self) -> [Rgb; 256] {
        if self.generate_extended {
            let base = std::array::from_fn(|i| self.palette(i));
            laztty_ghostty::RenderColors::generated_palette(
                &base,
                self.background(),
                self.foreground(),
            )
        } else {
            std::array::from_fn(|i| self.palette(i))
        }
    }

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
                let blank = Cell::blank(default_fg, default_bg, true);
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
