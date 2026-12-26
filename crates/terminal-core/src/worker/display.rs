use super::lock_or_recover;
use crate::{Frame, FrameHistory, FrameMode, Modes, Screen, Shared, TerminalProgress, UserVars};
use std::sync::Arc;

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

pub(crate) struct PublishedDisplay {
    pub status: Arc<Display>,
    /// One fallback per terminal, not a frame per attachment.
    pub cached: Arc<DisplayFrame>,
}

impl Shared {
    pub(crate) fn remember_view(&self, frame: &mut Frame, history: FrameHistory, revision: u64) {
        if self.frame_mode != FrameMode::OnDemand {
            return;
        }
        // Share the completed cell grid. Do not pin stale image buffers or
        // leave a dead pane reporting an already-expired animation deadline.
        let images = std::mem::take(&mut frame.images);
        let deadline = frame.next_image_frame.take();
        let cached = Arc::new(DisplayFrame {
            frame: frame.clone(),
            history: FrameHistory {
                rows: history.rows,
                screen_revision: None,
            },
            revision,
        });
        frame.images = images;
        frame.next_image_frame = deadline;
        let previous = {
            let mut latest = lock_or_recover(&self.display);
            std::mem::replace(&mut latest.cached, cached)
        };
        drop(previous);
    }
}

/// State that the server can inspect without a frame extraction or a worker round trip.
pub(crate) struct Display {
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
    pub title: String,
}

impl Display {
    pub(super) fn capture(screen: &Screen, frame: Option<&Frame>) -> Self {
        // Synchronized output also freezes the displayed metadata.
        let frame = frame.or_else(|| screen.ghostty.held_frame());
        let scroll_limit = screen.ghostty.max_scroll_offset();
        let scroll_offset = frame.map_or_else(
            || screen.ghostty.scroll_offset(),
            |frame| frame.scroll_offset,
        );
        let grid = frame.map_or_else(|| screen.ghostty.native().grid_size(), |f| (f.cols, f.rows));
        let fallback_scroll_fraction = if scroll_offset < scroll_limit {
            screen.scroll_fraction
        } else {
            0.0
        };
        let scroll_fraction = frame.map_or(fallback_scroll_fraction, |f| f.scroll_fraction);
        let directory =
            frame.map_or_else(|| screen.directory.display.clone(), |f| f.directory.clone());
        let progress = frame.map_or_else(|| screen.displayed_progress(), |f| f.progress);
        let user_vars = frame.map_or_else(|| screen.user_vars.clone(), |f| f.user_vars.clone());
        let title = frame.map_or_else(|| screen.title.clone(), |f| f.title.clone());
        Self {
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
            title,
        }
    }
}
