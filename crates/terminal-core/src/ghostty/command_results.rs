#![forbid(unsafe_code)]

use super::{Terminal, grid::GridSpace, pin::Pin};
use crate::CommandResultMark;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SemanticPrompt {
    PrimaryPrompt,
    CommandStart,
    CommandEnd(Option<i32>),
}

#[derive(Default)]
pub(super) struct CommandResults {
    start: Option<Pin>,
    results: Vec<TrackedResult>,
}

struct TrackedResult {
    pin: Pin,
    exit_code: i32,
}

impl CommandResults {
    fn finish(&mut self, exit_code: Option<i32>) {
        let Some(pin) = self.start.take() else {
            return;
        };
        let Some(start) = pin.point(GridSpace::Screen) else {
            return;
        };
        self.results.retain(|result| {
            result
                .pin
                .point(GridSpace::Screen)
                .is_some_and(|point| point.y != start.y)
        });
        if let Some(exit_code) = exit_code {
            self.results.push(TrackedResult { pin, exit_code });
        }
    }
}

impl Terminal {
    pub(crate) fn semantic_prompt(&mut self, event: SemanticPrompt) {
        let screen = usize::from(self.alternate());
        match event {
            SemanticPrompt::CommandEnd(exit_code) => self.command_results[screen].finish(exit_code),
            SemanticPrompt::PrimaryPrompt | SemanticPrompt::CommandStart => {
                // C may arrive after the newline before the output. Keep the
                // prompt row when the shell has already supplied it.
                if event == SemanticPrompt::PrimaryPrompt
                    || self.command_results[screen].start.is_none()
                {
                    let (_, row) = self.cursor_position();
                    self.command_results[screen].start =
                        self.pin_at(GridSpace::Active, 0, row.into()).ok();
                }
            }
        }
    }

    pub(crate) fn reset_command_results(&mut self) {
        self.command_results = Default::default();
    }

    pub(super) fn prune_command_results(&mut self) {
        for results in &mut self.command_results {
            results.results.retain(|result| result.pin.has_value());
        }
    }

    pub(super) fn visible_command_results(&self, preceding: bool) -> Vec<CommandResultMark> {
        let results = &self.command_results[usize::from(self.alternate())].results;
        if results.is_empty() {
            return Vec::new();
        }
        let viewport = self.scrollbar();
        let offset = viewport.offset as i64;
        let visible = if preceding { -1 } else { 0 }..viewport.len as i64;
        let mut marks: Vec<_> = results
            .iter()
            .rev()
            .filter_map(|result| {
                let point = result.pin.point(GridSpace::Screen)?;
                let row = i64::from(point.y) - offset;
                visible.contains(&row).then_some(CommandResultMark {
                    col: 0,
                    row: row as i32,
                    exit_code: result.exit_code,
                })
            })
            .collect();
        marks.sort_by_key(|mark| mark.row);
        marks.dedup_by_key(|mark| mark.row);
        marks
    }
}
