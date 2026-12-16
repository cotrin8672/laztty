use crate::{Frame, FrameHistory, Modes, Screen, TerminalProgress, UserVars};
use std::{sync::Arc, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameMode {
    /// Keep a complete default viewport for consumers that cannot wait on the worker.
    Cache,
    /// Publish metadata; a session window asks for its own viewport when needed.
    OnDemand,
}

pub(crate) struct DisplayFrame {
    pub frame: Frame,
    pub history: FrameHistory,
    pub revision: u64,
}

impl DisplayFrame {
    pub fn capture(screen: &mut Screen) -> Self {
        Self {
            frame: screen.frame_for_display(true),
            history: screen.frame_history(),
            revision: screen.revision,
        }
    }

    pub fn with_history(&self, include_preceding: bool) -> (Frame, FrameHistory) {
        let mut frame = self.frame.clone();
        if !include_preceding {
            frame.omit_preceding();
        }
        (frame, self.history)
    }
}

/// State that the server can inspect without a frame extraction or a worker round trip.
pub(crate) struct Display {
    /// In on-demand mode this is only a fallback for a stopped worker. The
    /// status below describes current output even when this frame is stale.
    pub cached: Arc<DisplayFrame>,
    pub revision: u64,
    pub grid: (u16, u16),
    pub modes: Modes,
    pub scroll_limit: usize,
    pub scroll_offset: usize,
    pub scroll_fraction: f64,
    pub directory: Option<Arc<str>>,
    pub progress: Option<TerminalProgress>,
    pub program_status: Option<String>,
    pub user_vars: Arc<UserVars>,
}

impl Display {
    pub(super) fn capture(
        screen: &mut Screen,
        reuse: Option<Arc<DisplayFrame>>,
    ) -> (Self, Option<Instant>) {
        let on_demand = reuse.is_some();
        let (cached, next_image) = if let Some(cached) = reuse {
            // Image animation deadlines must still reach existing views.
            let next_image = screen.ghostty.tick_image_animation(Instant::now());
            screen.ghostty.native().trim_stale_render_images();
            (cached, next_image)
        } else {
            let cached = Arc::new(DisplayFrame::capture(screen));
            let next_image = cached.frame.next_image_frame;
            (cached, next_image)
        };
        let frame = if on_demand {
            // Synchronized output freezes view metadata as well as cells.
            screen.ghostty.held_frame()
        } else {
            Some(&cached.frame)
        };
        let scroll_limit = screen.ghostty.max_scroll_offset();
        let scroll_offset = frame.map_or_else(
            || screen.ghostty.scroll_offset(),
            |frame| frame.scroll_offset,
        );
        let grid = frame.map_or_else(|| screen.ghostty.native().grid_size(), |f| (f.cols, f.rows));
        let scroll_fraction = frame.map_or_else(
            || {
                if scroll_offset < scroll_limit {
                    screen.scroll_fraction
                } else {
                    0.0
                }
            },
            |f| f.scroll_fraction,
        );
        let directory =
            frame.map_or_else(|| screen.directory.display.clone(), |f| f.directory.clone());
        let progress = frame.map_or_else(|| screen.displayed_progress(), |f| f.progress);
        let user_vars = frame.map_or_else(|| screen.user_vars.clone(), |f| f.user_vars.clone());
        (
            Self {
                cached,
                revision: screen.revision,
                grid,
                modes: screen.ghostty.native().modes(),
                scroll_limit,
                scroll_offset,
                scroll_fraction,
                directory,
                progress,
                program_status: screen.program_status.summary(),
                user_vars,
            },
            next_image,
        )
    }
}
