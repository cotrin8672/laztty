use super::{GridSpace, Pin, Screen, Terminal, TerminalSession};
use crate::ghostty::{copy::CopyMode, selection::MouseSelection};
use crate::{CopyCommand, SelectionKind};
use laztty_ghostty::SelectionRange;

pub(super) struct Interaction {
    mouse: Option<MouseSelection>,
    copy: Option<CopyMode>,
    selection: Option<PinnedSelection>,
    contents: Option<Vec<u8>>,
    revision: u64,
}

pub(super) struct PinnedSelection {
    start: Pin,
    end: Pin,
    rectangle: bool,
    alternate: bool,
}

impl PinnedSelection {
    fn capture(terminal: &Terminal, range: SelectionRange) -> Option<Self> {
        let pin = |point: laztty_ghostty::GridPoint| {
            terminal.pin_at(GridSpace::Screen, point.x, point.y).ok()
        };
        Some(Self {
            start: pin(range.start)?,
            end: pin(range.end)?,
            rectangle: range.rectangle,
            alternate: terminal.native.alternate(),
        })
    }

    fn range(&self, alternate: bool) -> Option<SelectionRange> {
        if self.alternate != alternate {
            return None;
        }
        Some(SelectionRange {
            start: self.start.point(GridSpace::Screen)?,
            end: self.end.point(GridSpace::Screen)?,
            rectangle: self.rectangle,
        })
    }
}

impl Terminal {
    pub(in crate::ghostty) fn track_selection(&mut self, range: Option<SelectionRange>) {
        if self.attached_viewports.tracking {
            self.attached_viewports.selection =
                range.and_then(|r| PinnedSelection::capture(self, r));
        }
    }

    // Native selection is terminal-wide. Install it only during this view's
    // operation, using tracked grid pins so output can move both endpoints.
    pub(super) fn enter_interaction(&mut self, id: u64, revision: u64) {
        self.attached_viewports.tracking = true;
        let Some(state) = self.attached_viewports.interactions.remove(&id) else {
            return;
        };
        self.mouse_selection = state.mouse;
        self.copy = state.copy;
        if let Some(selection) = state.selection {
            let range = selection.range(self.native.alternate());
            if range.is_some() && self.native.set_selection(range) {
                self.selection_contents = state.contents;
                self.attached_viewports.selection = Some(selection);
                self.invalidate_changed_selection(state.revision != revision);
            } else {
                self.clear_selection();
            }
        }
    }

    pub(super) fn leave_interaction(&mut self, id: u64, revision: u64) {
        self.attached_viewports.tracking = false;
        let state = Interaction {
            revision,
            mouse: self.mouse_selection.take(),
            copy: self.copy.take(),
            selection: self.attached_viewports.selection.take(),
            contents: self.selection_contents.take(),
        };
        if state.contents.is_some() || state.selection.is_some() {
            self.native.set_selection(None);
        }
        if state.mouse.is_some() || state.copy.is_some() {
            self.attached_viewports.interactions.insert(id, state);
        }
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum SelectionGesture {
    Start,
    Word,
    Line,
    Block,
    Shift { block: bool },
    Extend,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct SelectionHit {
    pub col: u16,
    pub row: i32,
    pub right: bool,
    pub scroll_offset: u32,
    pub screen_revision: u64,
    pub gesture: SelectionGesture,
}

// The active output may have scrolled between presentation and a mouse
// gesture. Keep only row anchors for recent frames, never their cell data.
pub(super) struct PresentedRows {
    revision: u64,
    offset: u32,
    alternate: bool,
    top: Pin,
}

impl Screen {
    pub(super) fn remember_presented_rows(&mut self, id: u64) {
        if self.ghostty.hold_deadline().is_some() {
            return;
        }
        let offset = self.ghostty.scroll_offset() as u32;
        let alternate = self.ghostty.native.alternate();
        if self
            .ghostty
            .attached_viewports
            .frames
            .get(&id)
            .and_then(|frames| frames.back())
            .is_some_and(|last| {
                last.revision == self.revision
                    && last.offset == offset
                    && last.alternate == alternate
            })
        {
            return;
        }
        let Ok(top) = self.ghostty.pin_at(GridSpace::Viewport, 0, 0) else {
            return;
        };
        let frames = self
            .ghostty
            .attached_viewports
            .frames
            .entry(id)
            .or_default();
        // Bound native pins even if the attachment never sends any input.
        if frames.len() == 8 {
            frames.pop_front();
        }
        frames.push_back(PresentedRows {
            revision: self.revision,
            offset,
            alternate,
            top,
        });
    }

    fn selection_offset(&self, id: u64, hit: &SelectionHit) -> Option<u32> {
        if self.revision == hit.screen_revision {
            return Some(hit.scroll_offset);
        }
        let alternate = self.ghostty.native.alternate();
        let frame = self
            .ghostty
            .attached_viewports
            .frames
            .get(&id)?
            .iter()
            .rev()
            .find(|frame| {
                frame.revision == hit.screen_revision
                    && frame.offset == hit.scroll_offset
                    && frame.alternate == alternate
            })?;
        let top = frame.top.point(GridSpace::Screen)?.y;
        self.ghostty.native.history_rows().checked_sub(top)
    }

    fn select_hit(&mut self, id: u64, hit: SelectionHit) {
        let Some(offset) = self.selection_offset(id, &hit) else {
            return;
        };
        let Some(row) = self.row_at_scroll_offset(hit.row, offset, true) else {
            return;
        };
        let SelectionHit {
            col,
            right,
            gesture,
            ..
        } = hit;
        let kind = match gesture {
            SelectionGesture::Start => SelectionKind::Simple,
            SelectionGesture::Word => SelectionKind::Word,
            SelectionGesture::Line => SelectionKind::Line,
            SelectionGesture::Block => SelectionKind::Block,
            SelectionGesture::Shift { block } => {
                return self.ghostty.selection_shift_click(col, row, right, block);
            }
            SelectionGesture::Extend => return self.ghostty.selection_extend(col, row, right),
        };
        self.ghostty.selection_start(col, row, right, kind);
    }
}

impl TerminalSession {
    pub fn select_attachment(&self, id: u64, hit: SelectionHit) {
        self.worker.query(move |screen| {
            screen.with_attachment_viewport(id, |screen| screen.select_hit(id, hit))
        });
    }

    pub fn attachment_selection(&self, id: u64) -> Option<String> {
        self.worker.query(move |screen| {
            screen.with_attachment_viewport(id, |screen| screen.selected_text())
        })
    }

    pub fn attachment_copy_command(
        &self,
        id: u64,
        command: CopyCommand,
        repeats: u16,
        target: Option<char>,
    ) {
        self.worker.query(move |screen| {
            screen.with_attachment_viewport(id, |screen| {
                let before = screen.ghostty.scroll_offset();
                if !target.is_some_and(|c| screen.ghostty.copy_jump_target(c)) {
                    for _ in 0..repeats.clamp(1, 256) {
                        screen.ghostty.copy_command(command);
                    }
                }
                if matches!(command, CopyCommand::Start | CopyCommand::Close)
                    || before != screen.ghostty.scroll_offset()
                {
                    screen.scroll_fraction = 0.;
                    screen.save_attachment_position(id);
                }
            })
        });
    }
}
