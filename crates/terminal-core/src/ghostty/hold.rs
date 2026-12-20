#![forbid(unsafe_code)]

use super::Terminal;
use crate::{Frame, InlineTicket, WebviewPlacement};
use std::time::{Duration, Instant};

// Match the legacy VTE synchronized output timeout.
const HOLD_TIMEOUT: Duration = Duration::from_millis(150);
pub(crate) use laztty_ghostty::SYNCHRONIZED_OUTPUT_MODE;

pub(super) struct HeldFrame {
    pub(super) frame: Option<Frame>,
    pub(super) placed: Vec<InlineTicket>,
    deadline: Instant,
}

impl HeldFrame {
    pub(super) fn placements(&self, preceding: bool) -> Vec<WebviewPlacement> {
        self.frame.as_ref().map_or_else(Vec::new, |frame| {
            frame
                .webviews
                .iter()
                .filter(|view| {
                    view.candidate(frame.cols, frame.rows, preceding) && self.contains(view)
                })
                .cloned()
                .collect()
        })
    }

    // Explicitly retired pages cannot keep a held hit target.
    pub(super) fn contains(&self, view: &WebviewPlacement) -> bool {
        self.placed.iter().any(|id| id.as_str() == view.id)
    }
}

impl Terminal {
    pub(crate) fn needs_hold_frame(&self) -> bool {
        self.hold.is_none() && self.native.render_held()
    }

    pub(crate) fn observe_hold(&mut self, frame: Option<Frame>) {
        if self.native.render_held() {
            if self.hold.is_none() {
                self.hold = Some(HeldFrame {
                    frame,
                    placed: self.anchors.iter().map(|anchor| anchor.id).collect(),
                    deadline: Instant::now() + HOLD_TIMEOUT,
                });
            }
        } else if self.hold.take().is_some() {
            self.clear_attached_hold_frames();
        }
    }

    pub(crate) fn held_frame(&self) -> Option<&Frame> {
        self.hold.as_ref()?.frame.as_ref()
    }

    pub(crate) fn hold_deadline(&self) -> Option<Instant> {
        self.hold.as_ref().map(|hold| hold.deadline)
    }

    pub(crate) fn release_render_hold(&mut self) -> bool {
        if self.hold.is_none() {
            return false;
        }
        self.native.release_render_hold();
        self.observe_hold(None);
        true
    }
}
