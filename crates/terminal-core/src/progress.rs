use crate::{Screen, TerminalSession};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressState {
    Normal,
    Error,
    Indeterminate,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalProgress {
    pub state: ProgressState,
    /// Percentage from 0 to 100, when known and determinate.
    pub percent: Option<u8>,
}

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
