use super::{GridSpace, Pin, Terminal};
use crate::{Frame, FrameHistory, Screen, Scroll, TerminalSession};
use anyhow::Result;
use std::{collections::BTreeMap, sync::atomic::Ordering};

mod interaction;
#[cfg(test)]
mod tests;
pub use interaction::{SelectionGesture, SelectionHit};

#[derive(Default)]
pub(super) struct AttachedViewports {
    frames: BTreeMap<u64, std::collections::VecDeque<interaction::PresentedRows>>,
    interactions: BTreeMap<u64, interaction::Interaction>,
    tracking: bool,
    selection: Option<interaction::PinnedSelection>,
    history: BTreeMap<u64, HistoryViewport>,
    held: BTreeMap<u64, Frame>,
}

struct HistoryViewport {
    top: Pin,
    fraction: f64,
}

impl TerminalSession {
    pub fn frame_for_attachment(
        &self,
        attachment: u64,
        include_preceding: bool,
    ) -> (Frame, FrameHistory) {
        self.acknowledge_redraw();
        let shared = self.shared.clone();
        self.worker
            .try_query(move |screen| {
                let mut frame = screen.attachment_frame(attachment, include_preceding);
                let history = screen.frame_history();
                shared.remember_view(&mut frame, history, screen.revision);
                (frame, history)
            })
            .unwrap_or_else(|_| {
                let (mut frame, mut history) = self.cached_frame().with_history(include_preceding);
                frame.next_image_frame = None;
                history.screen_revision = None;
                (frame, history)
            })
    }

    pub fn scroll_attachment_for_frame(&self, attachment: u64, rows: f64, shift: bool) -> bool {
        self.scroll_attachment(attachment, move |screen| screen.scroll_history(rows, shift))
    }

    pub fn scroll_attachment_by_lines(&self, attachment: u64, lines: i32) -> bool {
        self.scroll_attachment(attachment, move |screen| {
            screen.set_scroll(Scroll::Delta(lines))
        })
    }

    pub fn scroll_attachment_by_prompt(&self, attachment: u64, prompts: i16) -> bool {
        self.scroll_attachment(attachment, move |screen| {
            screen.set_scroll(Scroll::Prompts(prompts))
        })
    }

    fn scroll_attachment(
        &self,
        attachment: u64,
        scroll: impl FnOnce(&mut Screen) -> bool + Send + 'static,
    ) -> bool {
        self.worker.update(true, move |screen| {
            let held = screen.ghostty.hold_deadline().is_some();
            let moved = screen.scroll_attachment(attachment, scroll);
            let released = held && screen.ghostty.hold_deadline().is_none();
            (moved, released)
        })
    }

    pub fn forget_attachment_viewport(&self, attachment: u64) {
        self.worker.query(move |screen| {
            let viewports = &mut screen.ghostty.attached_viewports;
            viewports.frames.remove(&attachment);
            viewports.history.remove(&attachment);
            viewports.held.remove(&attachment);
            viewports.interactions.remove(&attachment);
        });
    }

    /// With application input serialized by the attached session, return the
    /// requesting view to the live area when this operation sends input.
    pub fn follow_attachment_after_input<T>(
        &self,
        attachment: u64,
        input: impl FnOnce() -> Result<T>,
    ) -> Result<(T, bool)> {
        let browsing = self.worker.try_query(move |screen| {
            let views = &screen.ghostty.attached_viewports;
            views.interactions.contains_key(&attachment)
                || (!screen.ghostty.native.alternate() && views.history.contains_key(&attachment))
        })?;
        let before = self.shared.input_revision.load(Ordering::Acquire);
        let result = input()?;
        let changed = browsing
            && self.shared.input_revision.load(Ordering::Acquire) != before
            && self.worker.try_query(move |screen| {
                let views = &mut screen.ghostty.attached_viewports;
                let selected = views.interactions.remove(&attachment).is_some();
                let scrolled = !screen.ghostty.native.alternate()
                    && views.history.remove(&attachment).is_some();
                selected || scrolled
            })?;
        Ok((result, changed))
    }
}

impl Screen {
    fn attachment_frame(&mut self, attachment: u64, include_preceding: bool) -> Frame {
        if let Some(held) = &self.ghostty.hold
            && let Some(frame) = self.ghostty.attached_viewports.held.get(&attachment)
        {
            let mut frame = frame.clone();
            if !include_preceding {
                frame.omit_preceding();
            }
            frame.webviews.retain(|view| held.contains(view));
            return frame;
        }
        self.with_attachment_viewport(attachment, |screen| {
            screen.remember_presented_rows(attachment);
            screen.frame_for_display(include_preceding)
        })
    }

    pub(crate) fn capture_attached_hold_frames(&mut self) {
        if self.ghostty.native.alternate() {
            return;
        }
        let attachments: Vec<_> = self
            .ghostty
            .attached_viewports
            .history
            .keys()
            .copied()
            .collect();
        for attachment in attachments {
            let frame = self.with_attachment_viewport(attachment, |screen| {
                screen.ghostty.frame_with_overscan(screen, true, true)
            });
            if let Some(frame) = frame {
                self.ghostty
                    .attached_viewports
                    .held
                    .insert(attachment, frame);
            }
        }
    }

    fn scroll_attachment(
        &mut self,
        attachment: u64,
        scroll: impl FnOnce(&mut Screen) -> bool,
    ) -> bool {
        if self.ghostty.native.alternate() {
            return false;
        }
        self.with_attachment_viewport(attachment, |screen| {
            scroll(screen) && screen.save_attachment_position(attachment)
        })
    }

    pub(crate) fn save_attachment_position(&mut self, attachment: u64) -> bool {
        let offset = self.ghostty.scroll_offset();
        let fraction = self.scroll_fraction;
        if offset == 0 && fraction == 0. {
            self.ghostty.attached_viewports.history.remove(&attachment);
        } else {
            let Ok(top) = self.ghostty.pin_at(GridSpace::Viewport, 0, 0) else {
                return false;
            };
            self.ghostty
                .attached_viewports
                .history
                .insert(attachment, HistoryViewport { top, fraction });
        }
        true
    }

    pub(crate) fn with_attachment_viewport<R>(
        &mut self,
        attachment: u64,
        operation: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let max = self.ghostty.max_scroll_offset();
        let saved_row = max.saturating_sub(self.ghostty.scroll_offset());
        let saved_fraction = self.scroll_fraction;
        let (row, fraction) = self.attachment_position(attachment, max);

        // Ghostty has one native viewport. Render and scroll against this
        // attachment's position while holding the screen lock. The PTY parser
        // resumes with the original viewport and all tracked row pins intact.
        if saved_row != row {
            self.ghostty.scroll_to_row(row, max);
        }
        self.scroll_fraction = fraction;
        self.ghostty.enter_interaction(attachment, self.revision);
        let result = operation(self);
        self.ghostty.leave_interaction(attachment, self.revision);
        if self.ghostty.scroll_offset() != max - saved_row {
            self.ghostty.scroll_to_row(saved_row, max);
        }
        self.scroll_fraction = saved_fraction;
        result
    }

    fn attachment_position(&mut self, attachment: u64, bottom: usize) -> (usize, f64) {
        if self.ghostty.native.alternate() {
            return (bottom, 0.);
        }
        let history = &mut self.ghostty.attached_viewports.history;
        let Some(viewport) = history.get(&attachment) else {
            return (bottom, 0.);
        };
        if bottom != 0 {
            match viewport.top.point(GridSpace::Screen) {
                // The tracked content was evicted. Stay at the oldest row
                // until the user scrolls again or the history is cleared.
                None => return (0, 0.),
                Some(top) if (top.y as usize) < bottom => {
                    let fraction = if top.y == 0 { 0. } else { viewport.fraction };
                    return (top.y as usize, fraction);
                }
                Some(top) if top.y as usize == bottom && viewport.fraction != 0. => {
                    return (bottom, viewport.fraction);
                }
                Some(_) => (),
            }
        }
        history.remove(&attachment);
        (bottom, 0.)
    }
}

impl Terminal {
    fn scroll_to_row(&mut self, row: usize, bottom: usize) {
        let action = if row == bottom {
            Scroll::Bottom
        } else {
            Scroll::Row(row)
        };
        self.scroll(action);
    }

    pub(crate) fn reset_attached_history(&mut self) {
        self.attached_viewports.frames.clear();
        self.attached_viewports.history.clear();
    }

    pub(super) fn clear_attached_hold_frames(&mut self) {
        self.attached_viewports.held.clear();
    }

    pub(super) fn reconcile_attached_viewports_after_resize(&mut self) {
        self.attached_viewports.frames.clear();
        if self.attached_viewports.history.is_empty() {
            return;
        }
        if !self.native.alternate() && self.native.history_rows() == 0 {
            self.reset_attached_history();
            return;
        }
        self.attached_viewports.history.retain(|_, viewport| {
            viewport
                .top
                .point(GridSpace::Active)
                .is_none_or(|top| top.y == 0 && viewport.fraction != 0.)
        });
    }
}
