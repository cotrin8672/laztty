use super::{AttachedWindow, Command, Hit, Input, PanePixels, Pointer, shifted_row};
use crate::{host::pointer::drag_scroll, session_wire::HistoryAction};
use laztty_core::{Modifiers, SelectionGesture as Gesture, SelectionHit, SelectionKind};
use std::time::{Duration, Instant};

pub(super) struct Selection {
    pane: u64,
    last: SelectionHit,
    next: Instant,
}

impl Pointer {
    fn selection_gesture(&mut self, mods: Modifiers, reporting: bool) -> Option<Gesture> {
        let point = self.position?;
        if mods.ctrl {
            return None;
        }
        // Shift bypasses mouse reporting. Only outside a TUI does it extend
        // the existing selection instead of starting a new one.
        Some(if mods.shift && !reporting {
            Gesture::Shift { block: mods.alt }
        } else if mods.alt {
            Gesture::Block
        } else {
            match self.clicks.at(point.x, point.y) {
                SelectionKind::Word => Gesture::Word,
                SelectionKind::Line => Gesture::Line,
                _ => Gesture::Start,
            }
        })
    }

    pub(super) fn selection_hit(&self, hit: Hit, gesture: Gesture) -> Option<SelectionHit> {
        let viewport = self.presented_history.get(&hit.pane)?;
        let pixels = hit.pixels;
        Some(SelectionHit {
            gesture,
            col: hit.col,
            row: shifted_row(
                i64::from(pixels.y),
                pixels.cell_height,
                viewport.displacement,
            ),
            right: pixels.x % pixels.cell_width >= pixels.cell_width.div_ceil(2),
            scroll_offset: viewport.scroll_offset,
            screen_revision: viewport.screen_revision,
        })
    }
}

impl AttachedWindow {
    pub(super) fn start_selection(&mut self, hit: Hit, mods: Modifiers) {
        if !self.client.history || self.history_active() {
            return;
        }
        let Some(gesture) = self
            .pointer
            .selection_gesture(mods, hit.modes.mouse_reporting)
        else {
            return;
        };
        let pane = hit.pane;
        self.press_link(matches!(gesture, Gesture::Start));
        if let Some(last) = self.pointer.selection_hit(hit, gesture)
            && self.send(Command::History {
                pane,
                action: HistoryAction::Select(last),
            })
        {
            self.pointer.selection = Some(Selection {
                pane,
                last,
                next: Instant::now(),
            });
        }
    }

    pub(super) fn extend_selection(&mut self, release: bool) -> bool {
        let Some(selection) = self.pointer.selection.as_ref() else {
            return false;
        };
        let pane = selection.pane;
        let old = selection.last;
        if let Some(hit) = self.hit(Some(pane))
            && let Some(next) = self.pointer.selection_hit(hit, Gesture::Extend)
            && (old.col, old.row, old.right, old.scroll_offset)
                != (next.col, next.row, next.right, next.scroll_offset)
            && self.send(Command::History {
                pane,
                action: HistoryAction::Select(next),
            })
            && let Some(selection) = self.pointer.selection.as_mut()
        {
            selection.last = next;
            self.pointer.links.cancel_click();
        }
        if release {
            self.release_link();
            self.pointer.selection = None;
            self.send(Command::History {
                pane,
                action: HistoryAction::Copy,
            });
        }
        true
    }

    pub(in crate::session_window) fn selection_timer(&mut self, now: Instant) -> Option<Instant> {
        let selection = self.pointer.selection.as_ref()?;
        let pane = selection.pane;
        let point = self.pointer.position?;
        let placement = self
            .scene
            .as_ref()?
            .panes
            .iter()
            .find(|p| p.placement.id == pane)?
            .placement;
        let cell = self.renderer.cell_size();
        let pixels = PanePixels::live_terminal(
            self.presented_split.as_ref(),
            placement,
            self.body_grid(),
            cell,
        )?;
        let top = i64::from(pixels.origin.1);
        let ch = i64::from(cell.1);
        let delta = drag_scroll(
            i64::from(point.y),
            top,
            top + ch * i64::from(placement.rect.h),
            ch,
        );
        if delta == 0 {
            return None;
        }
        if selection.next > now {
            return Some(selection.next);
        }
        self.extend_selection(false);
        self.input_at(pane, Input::Scroll(delta));
        let next = now + Duration::from_millis(50);
        self.pointer.selection.as_mut()?.next = next;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_state::report_mouse_press;
    use laztty_core::MouseButton;
    use windows_sys::Win32::Foundation::POINT;

    #[test]
    fn shift_bypasses_reporting_without_extending_a_prior_tui_selection() {
        let mut pointer = Pointer {
            position: Some(POINT { x: 10, y: 10 }),
            ..Default::default()
        };
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..plain
        };
        let block = Modifiers { alt: true, ..shift };
        assert!(report_mouse_press(true, true, plain, MouseButton::Left));
        assert!(!report_mouse_press(true, true, shift, MouseButton::Left));
        assert!(matches!(
            pointer.selection_gesture(shift, true),
            Some(Gesture::Start)
        ));
        assert!(matches!(
            pointer.selection_gesture(block, true),
            Some(Gesture::Block)
        ));
        assert!(matches!(
            pointer.selection_gesture(block, false),
            Some(Gesture::Shift { block: true })
        ));
        assert!(
            pointer
                .selection_gesture(
                    Modifiers {
                        ctrl: true,
                        ..shift
                    },
                    true
                )
                .is_none()
        );
    }
}
