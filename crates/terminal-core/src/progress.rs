use crate::{Screen, TerminalSession};
pub use laztty_ghostty::{ProgressState, TerminalProgress};

impl TerminalSession {
    pub fn progress(&self) -> Option<TerminalProgress> {
        self.shared.screen.lock().unwrap().displayed_progress()
    }
}

impl Screen {
    pub(crate) fn update_progress(&mut self, report: Option<TerminalProgress>) {
        self.progress = report.map(|report| {
            let previous = self.progress.and_then(|progress| progress.percent);
            let percent = match report.state {
                ProgressState::Normal => report.percent,
                // Keep the last value for a later pause or error without a percentage.
                ProgressState::Indeterminate => previous,
                ProgressState::Error | ProgressState::Paused => {
                    report.percent.filter(|&percent| percent > 0).or(previous)
                }
            };
            TerminalProgress { percent, ..report }
        });
    }

    pub(crate) fn displayed_progress(&self) -> Option<TerminalProgress> {
        self.progress.map(|mut progress| {
            if progress.state == ProgressState::Indeterminate {
                progress.percent = None;
            }
            progress
        })
    }
}
