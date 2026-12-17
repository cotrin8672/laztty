use crate::GridPlacement;
use laztty_display::{Cursor, CursorShape, ExtraCursor, Frame};
use std::time::{Duration, Instant};

const DURATION: Duration = Duration::from_millis(40);

/// Logical cursors in a focused pane, before applying the blink phase.
#[derive(Clone, Debug)]
pub struct CursorAnimation {
    pub pane: u64,
    pub cursor: Option<Cursor>,
    pub extra_cursors: Vec<ExtraCursor>,
    pub frame_interval: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BaseSpace {
    pane: u64,
    pane_rect: [u16; 4],
    placement: GridPlacement,
    cell_size: (u32, u32),
    alternate_screen: bool,
    scroll_offset: usize,
}

#[derive(Clone, Copy)]
struct MainTarget {
    space: BaseSpace,
    shape: CursorShape,
    position: [f32; 2],
}

#[derive(Clone, Copy, PartialEq)]
struct ExtraItem {
    col: u16,
    row: u16,
    shape: CursorShape,
    position: [f32; 2],
}

#[derive(Clone)]
struct ExtraGroupTarget {
    space: BaseSpace,
    items: Vec<ExtraItem>,
}

#[derive(Clone)]
pub(crate) struct Target {
    main: Option<MainTarget>,
    extras: Option<ExtraGroupTarget>,
}

impl Target {
    pub(crate) fn new(
        animation: &CursorAnimation,
        frame: &Frame,
        pane_rect: [u16; 4],
        placement: GridPlacement,
        cell_size: (u32, u32),
    ) -> Option<Self> {
        let space = BaseSpace {
            pane: animation.pane,
            pane_rect,
            placement,
            cell_size,
            alternate_screen: frame.modes.alternate_screen,
            scroll_offset: frame.scroll_offset,
        };
        let main = animation
            .cursor
            .filter(|c| c.col < frame.cols && c.row < frame.rows)
            .map(|c| {
                let (x, y) = placement.cell_pixel((c.col.into(), c.row.into()), cell_size);
                MainTarget {
                    space,
                    shape: c.shape,
                    position: [x as f32, y as f32],
                }
            });
        let items: Vec<ExtraItem> = animation
            .extra_cursors
            .iter()
            .filter(|c| c.col < frame.cols && c.row < frame.rows)
            .map(|c| {
                let (x, y) = placement.cell_pixel((c.col.into(), c.row.into()), cell_size);
                ExtraItem {
                    col: c.col,
                    row: c.row,
                    shape: c.shape,
                    position: [x as f32, y as f32],
                }
            })
            .collect();
        let extras = (!items.is_empty()).then_some(ExtraGroupTarget { space, items });
        (main.is_some() || extras.is_some()).then_some(Self { main, extras })
    }
}

#[derive(Clone, Copy)]
struct Transition {
    from: [f32; 2],
    end: Instant,
}

trait TrackTarget: Clone {
    type Transition: Clone;
    type Shown: Clone + Default + PartialEq;

    fn compatible(old: &Self, target: &Self) -> bool;
    fn same_positions(old: &Self, target: &Self) -> bool;
    fn can_transition(old: &Self, target: &Self, shown: &Self::Shown) -> bool;
    fn start_transition(from: &Self::Shown, end: Instant) -> Self::Transition;
    fn transition_end(transition: &Self::Transition) -> Instant;
    fn transition_differs(transition: &Self::Transition, target: &Self) -> bool;
    fn transition_shown(transition: &Self::Transition, target: &Self, now: Instant) -> Self::Shown;
    fn settled_shown(&self) -> Self::Shown;
}

impl TrackTarget for MainTarget {
    type Transition = Transition;
    type Shown = [f32; 2];

    fn compatible(old: &Self, target: &Self) -> bool {
        old.space == target.space && old.shape == target.shape
    }

    fn same_positions(old: &Self, target: &Self) -> bool {
        old.position == target.position
    }

    fn can_transition(_: &Self, _: &Self, _: &Self::Shown) -> bool {
        true
    }

    fn start_transition(from: &Self::Shown, end: Instant) -> Self::Transition {
        Transition { from: *from, end }
    }

    fn transition_end(transition: &Self::Transition) -> Instant {
        transition.end
    }

    fn transition_differs(transition: &Self::Transition, target: &Self) -> bool {
        transition.from != target.position
    }

    fn transition_shown(transition: &Self::Transition, target: &Self, now: Instant) -> Self::Shown {
        interpolate(transition.from, target.position, transition.end, now)
    }

    fn settled_shown(&self) -> Self::Shown {
        self.position
    }
}

#[derive(Clone)]
struct ExtraTransition {
    from: Vec<[f32; 2]>,
    end: Instant,
}

impl TrackTarget for ExtraGroupTarget {
    type Transition = ExtraTransition;
    type Shown = Vec<[f32; 2]>;

    fn compatible(old: &Self, target: &Self) -> bool {
        old.space == target.space
            && old.items.len() == target.items.len()
            && old
                .items
                .iter()
                .zip(&target.items)
                .all(|(a, b)| a.shape == b.shape)
    }

    fn same_positions(old: &Self, target: &Self) -> bool {
        same_positions(&old.items, &target.items)
    }

    fn can_transition(old: &Self, target: &Self, shown: &Self::Shown) -> bool {
        has_common_delta(&old.items, &target.items) && shown.len() == target.items.len()
    }

    fn start_transition(from: &Self::Shown, end: Instant) -> Self::Transition {
        ExtraTransition {
            from: from.clone(),
            end,
        }
    }

    fn transition_end(transition: &Self::Transition) -> Instant {
        transition.end
    }

    fn transition_differs(transition: &Self::Transition, target: &Self) -> bool {
        transition
            .from
            .iter()
            .zip(&target.items)
            .any(|(from, to)| *from != to.position)
    }

    fn transition_shown(transition: &Self::Transition, target: &Self, now: Instant) -> Self::Shown {
        transition
            .from
            .iter()
            .zip(&target.items)
            .map(|(&from, to)| interpolate(from, to.position, transition.end, now))
            .collect()
    }

    fn settled_shown(&self) -> Self::Shown {
        self.items.iter().map(|item| item.position).collect()
    }
}

struct TrackMotion<T: TrackTarget> {
    target: Option<T>,
    shown: T::Shown,
    transition: Option<T::Transition>,
    deadline: Option<Instant>,
}

impl<T: TrackTarget> Default for TrackMotion<T> {
    fn default() -> Self {
        Self {
            target: None,
            shown: T::Shown::default(),
            transition: None,
            deadline: None,
        }
    }
}

impl<T: TrackTarget> Clone for TrackMotion<T> {
    fn clone(&self) -> Self {
        Self {
            target: self.target.clone(),
            shown: self.shown.clone(),
            transition: self.transition.clone(),
            deadline: self.deadline,
        }
    }
}

impl<T: TrackTarget> TrackMotion<T> {
    fn sample(&self, target: Option<T>, now: Instant, interval: Duration) -> Self {
        let Some(target) = target else {
            return Self::default();
        };
        let transition = self
            .target
            .as_ref()
            .filter(|old| T::compatible(old, &target))
            .and_then(|old| {
                if T::same_positions(old, &target) {
                    self.transition.clone()
                } else if T::can_transition(old, &target, &self.shown) {
                    // Give the first present a small head start.
                    let lead = (interval / 4).min(DURATION / 4);
                    Some(T::start_transition(&self.shown, now + DURATION - lead))
                } else {
                    None
                }
            })
            .filter(|motion| {
                T::transition_end(motion) > now && T::transition_differs(motion, &target)
            });
        let shown = match &transition {
            Some(motion) => T::transition_shown(motion, &target, now),
            None => target.settled_shown(),
        };
        let deadline = transition
            .as_ref()
            .map(|motion| (now + interval).min(T::transition_end(motion)));
        Self {
            target: Some(target),
            shown,
            transition,
            deadline,
        }
    }

    fn active_shown(&self) -> Option<&T::Shown> {
        self.transition.as_ref().map(|_| &self.shown)
    }

    fn retry_present(&mut self, now: Instant, interval: Duration) {
        self.deadline = self
            .transition
            .as_ref()
            .filter(|motion| now < T::transition_end(motion) + interval)
            .map(|_| now + interval);
    }
}

type MainMotion = TrackMotion<MainTarget>;
type ExtraMotion = TrackMotion<ExtraGroupTarget>;

fn interpolate(from: [f32; 2], to: [f32; 2], end: Instant, now: Instant) -> [f32; 2] {
    let remaining = end.duration_since(now).as_secs_f32() / DURATION.as_secs_f32();
    let weight = remaining * remaining;
    std::array::from_fn(|i| (to[i] + (from[i] - to[i]) * weight).round())
}

fn same_positions(old: &[ExtraItem], new: &[ExtraItem]) -> bool {
    old.iter().zip(new).all(|(a, b)| a.position == b.position)
}

fn has_common_delta(old: &[ExtraItem], new: &[ExtraItem]) -> bool {
    let Some((first_old, first_new)) = old.first().zip(new.first()) else {
        return false;
    };
    let dcol = i32::from(first_new.col) - i32::from(first_old.col);
    let drow = i32::from(first_new.row) - i32::from(first_old.row);
    old.iter().zip(new).all(|(a, b)| {
        i32::from(b.col) - i32::from(a.col) == dcol && i32::from(b.row) - i32::from(a.row) == drow
    })
}

#[derive(Default)]
pub(crate) struct Motion {
    main: MainMotion,
    extras: ExtraMotion,
    pub(crate) deadline: Option<Instant>,
}

impl Motion {
    /// Prepare the next frame. The caller keeps this state after a successful present.
    pub(crate) fn sample(&self, target: Target, now: Instant, interval: Duration) -> Self {
        let main = self.main.sample(target.main, now, interval);
        let extras = self.extras.sample(target.extras, now, interval);
        let deadline = [main.deadline, extras.deadline].into_iter().flatten().min();
        Self {
            main,
            extras,
            deadline,
        }
    }

    pub(crate) fn position(&self) -> Option<[f32; 2]> {
        self.main.active_shown().copied()
    }

    pub(crate) fn extra_positions(&self) -> Option<&[[f32; 2]]> {
        self.extras.active_shown().map(Vec::as_slice)
    }

    pub(crate) fn retry_present(&mut self, now: Instant, interval: Duration) {
        // Retain the last displayed position through a transient surface miss.
        // An occluded surface should stop waking once the motion has elapsed.
        self.main.retry_present(now, interval);
        self.extras.retry_present(now, interval);
        self.deadline = [self.main.deadline, self.extras.deadline]
            .into_iter()
            .flatten()
            .min();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(16);

    fn base_space() -> BaseSpace {
        BaseSpace {
            pane: 1,
            pane_rect: [0, 0, 10, 4],
            placement: GridPlacement {
                viewport: (100, 80),
                origin: (0, 0),
            },
            cell_size: (10, 20),
            alternate_screen: false,
            scroll_offset: 0,
        }
    }

    fn target(x: f32) -> Target {
        Target {
            main: Some(MainTarget {
                space: base_space(),
                shape: CursorShape::Block,
                position: [x, 0.],
            }),
            extras: None,
        }
    }

    fn extra_item(col: u16, row: u16, shape: CursorShape) -> ExtraItem {
        ExtraItem {
            col,
            row,
            shape,
            position: [f32::from(col) * 10., f32::from(row) * 20.],
        }
    }

    fn group_target(main_cell: Option<(u16, u16)>, extras: &[(u16, u16)]) -> Target {
        let space = base_space();
        Target {
            main: main_cell.map(|(col, row)| MainTarget {
                space,
                shape: CursorShape::Block,
                position: [f32::from(col) * 10., f32::from(row) * 20.],
            }),
            extras: (!extras.is_empty()).then(|| ExtraGroupTarget {
                space,
                items: extras
                    .iter()
                    .map(|&(col, row)| extra_item(col, row, CursorShape::Block))
                    .collect(),
            }),
        }
    }

    #[test]
    fn only_motion_schedules_frames_until_the_cursor_settles() {
        let start = Instant::now();
        let stationary = Motion::default().sample(target(10.), start, INTERVAL);
        assert_eq!(stationary.position(), None);
        assert_eq!(stationary.deadline, None);

        let moving = stationary.sample(target(50.), start, INTERVAL);
        assert_eq!(moving.position(), Some([18., 0.]));
        assert_eq!(moving.deadline, Some(start + INTERVAL));
        let second = moving.sample(target(50.), start + INTERVAL, INTERVAL);
        assert_eq!(second.position(), Some([40., 0.]));
        let end = start + Duration::from_millis(36);
        let mut last = second.sample(target(50.), end - Duration::from_millis(4), INTERVAL);
        assert_eq!(last.deadline, Some(end));
        let stopped = last.sample(target(50.), end, INTERVAL);
        assert_eq!(stopped.position(), None);
        assert_eq!(stopped.main.shown, [50., 0.]);
        assert_eq!(stopped.deadline, None);

        last.retry_present(end, INTERVAL);
        assert_eq!(last.deadline, Some(end + INTERVAL));
        last.retry_present(end + INTERVAL, INTERVAL);
        assert_eq!(last.deadline, None);
    }

    #[test]
    fn retargets_from_the_last_presented_position_and_rebases_at_screen_changes() {
        let start = Instant::now();
        let initial = Motion::default().sample(target(10.), start, INTERVAL);
        let shown = initial.sample(target(50.), start, INTERVAL);
        let reversed = shown.sample(target(10.), start + INTERVAL, INTERVAL);
        assert_eq!(reversed.position(), Some([16., 0.]));
        let mut alternate = target(90.);
        alternate.main.as_mut().unwrap().space.alternate_screen = true;
        let rebased = reversed.sample(alternate.clone(), start + INTERVAL, INTERVAL);
        assert_eq!(rebased.position(), None);
        assert_eq!(rebased.main.shown, [90., 0.]);
        assert_eq!(rebased.deadline, None);
        alternate.main.as_mut().unwrap().position = [80., 0.];
        let next = rebased.sample(alternate, start + INTERVAL, INTERVAL);
        assert_eq!(next.position(), Some([88., 0.]));
    }

    #[test]
    fn vertical_caret_tracks_inside_history_and_rebases_when_the_viewport_scrolls() {
        let start = Instant::now();
        let mut up = target(10.);
        up.main.as_mut().unwrap().position[1] = 20.;
        up.main.as_mut().unwrap().space.scroll_offset = 13;
        let mut down = up.clone();
        down.main.as_mut().unwrap().position[1] = 40.;

        let initial = Motion::default().sample(up.clone(), start, INTERVAL);
        let moving = initial.sample(down.clone(), start, INTERVAL);
        assert_eq!(moving.position(), Some([10., 24.]));
        let reversed = moving.sample(up, start + INTERVAL, INTERVAL);
        assert_eq!(reversed.position(), Some([10., 23.]));

        let mut scrolled = down;
        scrolled.main.as_mut().unwrap().space.scroll_offset += 1;
        let pinned = reversed.sample(scrolled.clone(), start + INTERVAL, INTERVAL);
        assert_eq!(pinned.position(), None);
        assert_eq!(pinned.main.shown, [10., 40.]);
        assert_eq!(pinned.deadline, None);
        scrolled.main.as_mut().unwrap().space.placement.origin.1 += 8;
        scrolled.main.as_mut().unwrap().position[1] += 8.;
        let moved = pinned.sample(scrolled, start + 2 * INTERVAL, INTERVAL);
        assert_eq!(moved.position(), None);
        assert_eq!(moved.main.shown, [10., 48.]);
    }

    #[test]
    fn extra_cursor_group_translation_matches_main_easing_and_retargets_rapidly() {
        let start = Instant::now();
        let initial = Motion::default().sample(
            group_target(Some((1, 0)), &[(1, 1), (1, 2)]),
            start,
            INTERVAL,
        );
        assert_eq!(initial.position(), None);
        assert_eq!(initial.extra_positions(), None);

        // Shift main and extra cursors together by (+4, 0) (e.g. horizontal motion).
        let moved = initial.sample(
            group_target(Some((5, 0)), &[(5, 1), (5, 2)]),
            start,
            INTERVAL,
        );
        assert_eq!(moved.position(), Some([18., 0.]));
        assert_eq!(moved.extra_positions(), Some(&[[18., 20.], [18., 40.]][..]));
        assert_eq!(moved.deadline, Some(start + INTERVAL));

        // Rapid follow-up shift (+1, 0) before the first transition settles retargets
        // from the current interpolated visual positions, in lockstep with main.
        let retargeted = moved.sample(
            group_target(Some((6, 0)), &[(6, 1), (6, 2)]),
            start + INTERVAL,
            INTERVAL,
        );
        let main_x = retargeted.position().unwrap()[0];
        assert_eq!(
            retargeted.extra_positions(),
            Some(&[[main_x, 20.], [main_x, 40.]][..])
        );
        assert!(main_x > 18. && main_x < 60.);

        // Settle at the end of the retargeted transition.
        let settled = retargeted.sample(
            group_target(Some((6, 0)), &[(6, 1), (6, 2)]),
            start + INTERVAL + Duration::from_millis(36),
            INTERVAL,
        );
        assert_eq!(settled.position(), None);
        assert_eq!(settled.extra_positions(), None);
        assert_eq!(settled.deadline, None);
    }

    #[test]
    fn extra_cursors_snap_when_mapping_is_ambiguous_and_animate_when_main_is_hidden() {
        let start = Instant::now();
        // Main hidden (?25l): extra cursors still animate on uniform translation.
        let initial =
            Motion::default().sample(group_target(None, &[(2, 1), (2, 2)]), start, INTERVAL);
        let shifted = initial.sample(group_target(None, &[(3, 1), (3, 2)]), start, INTERVAL);
        assert_eq!(shifted.position(), None);
        assert_eq!(
            shifted.extra_positions(),
            Some(&[[22., 20.], [22., 40.]][..])
        );
        assert_eq!(shifted.deadline, Some(start + INTERVAL));

        // Non-uniform delta snaps immediately.
        let ambiguous = shifted.sample(
            group_target(None, &[(4, 1), (6, 2)]),
            start + INTERVAL,
            INTERVAL,
        );
        assert_eq!(ambiguous.extra_positions(), None);
        assert_eq!(ambiguous.extras.shown, vec![[40., 20.], [60., 40.]]);
        assert_eq!(ambiguous.deadline, None);

        // Count change snaps immediately.
        let added = ambiguous.sample(
            group_target(None, &[(4, 1), (6, 2), (6, 3)]),
            start + 2 * INTERVAL,
            INTERVAL,
        );
        assert_eq!(added.extra_positions(), None);
        assert_eq!(added.deadline, None);

        // Shape change snaps immediately.
        let mut changed_shape = group_target(None, &[(5, 1), (7, 2), (7, 3)]);
        changed_shape.extras.as_mut().unwrap().items[0].shape = CursorShape::Beam;
        let snapped = added.sample(changed_shape, start + 3 * INTERVAL, INTERVAL);
        assert_eq!(snapped.extra_positions(), None);
        assert_eq!(snapped.deadline, None);
    }
}
