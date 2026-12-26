use super::{AttachedWindow, Command, Hit, Input, PanePixels, Pointer, shifted_row};
use crate::{
    host::pointer::drag_scroll,
    session_wire::{HistoryAction, LinkPoint},
};
use laztty_terminal_api::{Modifiers, SelectionGesture as Gesture, SelectionHit, SelectionKind};
use std::time::{Duration, Instant};

pub(super) struct Selection {
    pane: u64,
    last: SelectionHit,
    next: Instant,
}

impl Pointer {
    pub(super) fn selection_pane(&self) -> Option<u64> {
        self.selection.as_ref().map(|selection| selection.pane)
    }

    pub(in crate::session_window) fn stop_selection(&mut self, pane: u64) {
        if self.selection_pane() == Some(pane) {
            self.selection = None;
            self.links.cancel_click();
        }
    }

    fn finish_selection(
        &mut self,
        pane: u64,
        copy_on_select: bool,
        link: Option<LinkPoint>,
    ) -> Option<Command> {
        self.finish_link_selection(link);
        copy_on_select.then_some(Command::History {
            pane,
            action: HistoryAction::Copy,
        })
    }

    fn selection_scroll(
        &mut self,
        now: Instant,
        top: i64,
        rows: u16,
        ch: i64,
    ) -> Option<(Instant, i32)> {
        let selection = self.selection.as_mut()?;
        let y = i64::from(self.position?.y);
        let delta = drag_scroll(y, top, top + ch * i64::from(rows), ch);
        if delta == 0 {
            return None;
        }
        if selection.next > now {
            return Some((selection.next, 0));
        }
        selection.next = now + Duration::from_millis(50);
        Some((selection.next, delta))
    }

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
        if self.history_active() {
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
            // Ending the drag keeps a link click that is still waiting for
            // the server (#314); only the copy depends on `copy_on_select`.
            let point = self.link_point();
            let copy = self
                .pointer
                .finish_selection(pane, self.options.copy_on_select, point);
            self.open_clicked_link();
            if let Some(command) = copy {
                self.send(command);
            }
        }
        true
    }

    pub(in crate::session_window) fn selection_timer(&mut self, now: Instant) -> Option<Instant> {
        let pane = self.pointer.selection_pane()?;
        let placement = self
            .scene
            .as_ref()?
            .panes
            .iter()
            .find(|p| p.placement.id == pane)?
            .placement;
        let cell = self.visual.renderer.cell_size();
        let pixels = PanePixels::live_terminal(
            self.presented_split.as_ref(),
            placement,
            self.body_grid(),
            cell,
        )?;
        let (next, delta) = self.pointer.selection_scroll(
            now,
            i64::from(pixels.origin.1),
            placement.rect.h,
            i64::from(cell.1),
        )?;
        if delta != 0 {
            self.extend_selection(false);
            self.input_at(pane, Input::Scroll(delta));
        }
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Drag, Target, mouse_pixels, pointer_target, wheel_reaches_terminal};
    use super::*;
    use crate::window_state::report_mouse_press;
    use laztty_terminal_api::MouseButton;
    use windows_sys::Win32::Foundation::POINT;
    use winit::event::ElementState::{Pressed, Released};

    fn selecting(now: Instant) -> Pointer {
        Pointer {
            position: Some(POINT { x: 8, y: 9 }),
            selection: Some(Selection {
                pane: 7,
                last: SelectionHit {
                    col: 0,
                    row: 0,
                    right: false,
                    scroll_offset: 0,
                    screen_revision: 1,
                    gesture: Gesture::Start,
                },
                next: now,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn divider_consumes_other_buttons_and_wheel_until_left_release() {
        let mut pointer = Pointer {
            drag: Some(Drag::Sidebar(3)),
            ..Default::default()
        };
        for state in [Pressed, Released] {
            assert!(pointer.divider_button(state, MouseButton::Right));
            let target = pointer.target(|| panic!("a divider owns the pointer"));
            assert_eq!(target, Target::Divider);
            assert!(!target.web(|| panic!("wheel must not reach web content")));
        }
        assert!(pointer.divider_button(Released, MouseButton::Left));
        assert_eq!(pointer.target(|| true), Target::Chrome);
        assert!(!pointer.divider_button(Released, MouseButton::Left));
    }

    #[test]
    fn chrome_hits_beat_web_capture_and_body_dispatches_to_the_surface() {
        let pointer = Pointer::default();
        assert!(!pointer.target(|| true).web(|| panic!("chrome wins")));
        let body = pointer.target(|| false);
        for handled in [false, true] {
            assert_eq!(body.web(|| handled), handled);
        }
    }

    #[test]
    fn shift_selection_across_chrome_keeps_the_app_motion_and_its_own_release() {
        let mut pointer = selecting(Instant::now());
        let selection = pointer.selection.take();
        let hit = Hit {
            pane: 7,
            col: 0,
            row: 0,
            pixels: mouse_pixels((0, 0), (10, 20)),
            modes: Default::default(),
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        pointer.press = Some((MouseButton::Left, hit));
        assert!(!pointer.allows_selection(MouseButton::Right, shift));
        assert!(!pointer.allows_selection(MouseButton::Left, shift));
        pointer.press = Some((MouseButton::Right, hit));
        assert!(!pointer.allows_selection(MouseButton::Left, Modifiers::default()));
        assert!(!pointer.allows_selection(MouseButton::Right, shift));
        assert!(pointer.allows_selection(MouseButton::Left, shift));
        pointer.selection = selection;
        assert!(!pointer.allows_selection(MouseButton::Left, shift));
        for shift in [true, false] {
            let target = pointer.target(|| panic!("skip sidebar"));
            assert_eq!(target, Target::Terminal);
            assert!(!target.web(|| panic!("skip web views")));
            assert!(matches!(
                pointer.motion(shift),
                Some((
                    Some(7),
                    laztty_terminal_api::MouseEvent::Move(Some(MouseButton::Right))
                ))
            ));
        }
        pointer.stop_selection(7);
        assert!(pointer.take_button(MouseButton::Left).is_none());
        assert_eq!(pointer.target(|| true), Target::Terminal);
        assert_eq!(pointer.take_button(MouseButton::Right).unwrap().pane, 7);
        assert!(pointer.take_button(MouseButton::Right).is_none());
        assert_eq!(pointer.target(|| true), Target::Chrome);
        let pointer = selecting(Instant::now());
        assert!(pointer.motion(false).is_none());
        assert_eq!(pointer.target(|| true), Target::Terminal);
    }

    #[test]
    fn selection_release_respects_copy_on_select_without_leaving_a_drag() {
        for copy_on_select in [false, true] {
            let mut pointer = selecting(Instant::now());
            let command = pointer.finish_selection(7, copy_on_select, None);
            assert_eq!(pointer.selection_pane(), None);
            if copy_on_select {
                assert!(matches!(
                    command,
                    Some(Command::History {
                        pane: 7,
                        action: HistoryAction::Copy,
                    })
                ));
            } else {
                assert!(command.is_none());
            }
        }
    }

    #[test]
    fn copied_selection_stops_the_timer_without_clearing_a_different_pane() {
        let now = Instant::now();
        let mut pointer = selecting(now);
        let due = now + Duration::from_millis(50);
        let tick = |p: &mut Pointer, t| p.selection_scroll(t, 30, 4, 20);
        assert_eq!(tick(&mut pointer, now), Some((due, 2)));
        assert_eq!(
            tick(&mut pointer, due - Duration::from_millis(1)),
            Some((due, 0))
        );
        pointer.position.as_mut().unwrap().y = 109;
        assert_eq!(tick(&mut pointer, due), None);
        pointer.stop_selection(8);
        pointer.position.as_mut().unwrap().y = 110;
        let next = due + Duration::from_millis(50);
        assert_eq!(tick(&mut pointer, due), Some((next, -1)));
        pointer.stop_selection(7);
        assert_eq!(tick(&mut pointer, next), None);
    }

    #[test]
    fn pointer_priority_orders_drag_terminal_chrome_sidebar_body() {
        let mut pointer = Pointer {
            drag: Some(Drag::Sidebar(3)),
            ..Default::default()
        };
        assert_eq!(
            pointer_target(
                &pointer,
                || panic!("chrome"),
                || panic!("divider"),
                || panic!("sidebar"),
                false,
                false
            ),
            Target::Divider
        );
        pointer.drag = None;
        pointer.press = Some((
            MouseButton::Left,
            Hit {
                pane: 7,
                col: 0,
                row: 0,
                pixels: mouse_pixels((0, 0), (10, 20)),
                modes: Default::default(),
            },
        ));
        assert_eq!(
            pointer_target(
                &pointer,
                || panic!("chrome"),
                || panic!("divider"),
                || panic!("sidebar"),
                false,
                false
            ),
            Target::Terminal
        );
        pointer.press = None;
        assert_eq!(
            pointer_target(
                &pointer,
                || true,
                || panic!("divider"),
                || panic!("sidebar"),
                false,
                false
            ),
            Target::Chrome
        );
        assert_eq!(
            pointer_target(&pointer, || false, || false, || true, false, false),
            Target::Sidebar
        );
        assert_eq!(
            pointer_target(&pointer, || false, || false, || false, false, false),
            Target::Body
        );
        assert_eq!(
            pointer_target(
                &pointer,
                || panic!("chrome"),
                || false,
                || true,
                true,
                false
            ),
            Target::Body,
            "WebView capture outranks chrome, sidebar, and divider"
        );
        assert_eq!(
            pointer_target(
                &pointer,
                || panic!("chrome"),
                || false,
                || true,
                false,
                true
            ),
            Target::Body,
            "modal input outranks chrome and sidebar"
        );
    }

    #[test]
    fn sidebar_wheel_and_right_click_do_not_reach_the_terminal() {
        let pointer = Pointer {
            position: Some(POINT { x: 8, y: 9 }),
            ..Default::default()
        };
        let target = pointer_target(&pointer, || false, || false, || true, false, false);
        assert_eq!(target, Target::Sidebar);
        assert!(!wheel_reaches_terminal(target));
        assert!(!target.web(|| panic!("sidebar must not reach web content")));
        assert_ne!(target, Target::Terminal);
    }

    #[test]
    fn selection_started_in_terminal_still_ends_when_released_over_sidebar() {
        let now = Instant::now();
        let mut pointer = selecting(now);
        pointer.position = Some(POINT { x: 8, y: 9 });
        assert_eq!(
            pointer_target(&pointer, || false, || false, || true, false, false),
            Target::Terminal
        );
        pointer.stop_selection(7);
        assert!(pointer.selection_pane().is_none());
        assert_eq!(
            pointer_target(&pointer, || false, || false, || true, false, false),
            Target::Sidebar
        );
    }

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
