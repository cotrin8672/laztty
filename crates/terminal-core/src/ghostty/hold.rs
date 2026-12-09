#![forbid(unsafe_code)]

use super::{PlacementChange, Terminal};
use crate::{Frame, WebviewPlacement, WebviewState, inline_anchors::InlineTicket};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

// Match the legacy VTE synchronized output timeout.
const HOLD_TIMEOUT: Duration = Duration::from_millis(150);
pub(crate) use laztty_ghostty::SYNCHRONIZED_OUTPUT_MODE;

pub(super) struct HeldFrame {
    pub(super) frame: Option<Frame>,
    pub(super) placed: Vec<InlineTicket>,
    pub(super) changes: Vec<PlacementChange>,
    deadline: Instant,
}

impl HeldFrame {
    pub(super) fn state(&self, id: InlineTicket) -> WebviewState {
        if !self.placed.contains(&id) {
            WebviewState::Unplaced
        } else if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.webviews.iter().any(|view| view.id == id.as_str()))
        {
            WebviewState::Visible
        } else {
            WebviewState::Hidden
        }
    }

    pub(super) fn placements(
        &self,
        registrations: &HashSet<InlineTicket>,
    ) -> Vec<WebviewPlacement> {
        self.frame.as_ref().map_or_else(Vec::new, |frame| {
            frame
                .webviews
                .iter()
                .filter(|view| {
                    InlineTicket::parse(view.id.as_bytes())
                        .is_some_and(|id| registrations.contains(&id))
                })
                .cloned()
                .collect()
        })
    }

    pub(super) fn filter_placements(frame: &mut Frame, registrations: &HashSet<InlineTicket>) {
        frame.webviews.retain(|view| {
            InlineTicket::parse(view.id.as_bytes()).is_some_and(|id| registrations.contains(&id))
        });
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
                    changes: Vec::new(),
                    deadline: Instant::now() + HOLD_TIMEOUT,
                });
            }
        } else if let Some(held) = self.hold.take() {
            self.clear_attached_hold_frames();
            for change in held.changes {
                self.changed(change);
            }
        }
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
