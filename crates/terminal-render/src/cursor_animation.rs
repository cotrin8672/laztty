use crate::GridPlacement;
use laztty_core::{Cursor, CursorShape, Frame};
use std::time::{Duration, Instant};

const DURATION: Duration = Duration::from_millis(40);

/// The logical cursor in a focused pane, before applying the blink phase.
#[derive(Clone, Copy)]
pub struct CursorAnimation {
    pub pane: u64,
    pub cursor: Cursor,
    pub frame_interval: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Space {
    pane: u64,
    pane_rect: [u16; 4],
    placement: GridPlacement,
    cell_size: (u32, u32),
    alternate_screen: bool,
    scroll_offset: usize,
    shape: CursorShape,
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    space: Space,
    position: [f32; 2],
}

impl Target {
    pub(crate) fn new(
        animation: CursorAnimation,
        frame: &Frame,
        pane_rect: [u16; 4],
        placement: GridPlacement,
        cell_size: (u32, u32),
    ) -> Option<Self> {
        let Cursor {
            col, row, shape, ..
        } = animation.cursor;
        if col >= frame.cols || row >= frame.rows {
            return None;
        }
        let (x, y) = placement.cell_pixel((col.into(), row.into()), cell_size);
        Some(Self {
            space: Space {
                pane: animation.pane,
                pane_rect,
                placement,
                cell_size,
                alternate_screen: frame.modes.alternate_screen,
                scroll_offset: frame.scroll_offset,
                shape,
            },
            position: [x as f32, y as f32],
        })
    }
}

#[derive(Clone, Copy)]
struct Transition {
    from: [f32; 2],
    end: Instant,
}

#[derive(Default)]
pub(crate) struct Motion {
    target: Option<Target>,
    shown: [f32; 2],
    transition: Option<Transition>,
    pub(crate) deadline: Option<Instant>,
}

impl Motion {
    /// Prepare the next frame. The caller keeps this state after a successful present.
    pub(crate) fn sample(&self, target: Target, now: Instant, interval: Duration) -> Self {
        let transition = self
            .target
            .filter(|old| old.space == target.space)
            .and_then(|old| {
                if target.position == old.position {
                    self.transition
                } else {
                    // Give the first present a small head start.
                    let lead = (interval / 4).min(DURATION / 4);
                    Some(Transition {
                        from: self.shown,
                        end: now + DURATION - lead,
                    })
                }
            })
            .filter(|motion| motion.end > now && motion.from != target.position);
        let shown = transition.map_or(target.position, |motion| {
            let remaining = motion.end.duration_since(now).as_secs_f32() / DURATION.as_secs_f32();
            let weight = remaining * remaining;
            std::array::from_fn(|i| {
                (target.position[i] + (motion.from[i] - target.position[i]) * weight).round()
            })
        });
        Self {
            target: Some(target),
            shown,
            transition,
            deadline: transition.map(|motion| (now + interval).min(motion.end)),
        }
    }

    pub(crate) fn position(&self) -> Option<[f32; 2]> {
        self.transition.map(|_| self.shown)
    }

    pub(crate) fn retry_present(&mut self, now: Instant, interval: Duration) {
        // Retain the last displayed position through a transient surface miss.
        // An occluded surface should stop waking once the motion has elapsed.
        self.deadline = self
            .transition
            .filter(|motion| now < motion.end + interval)
            .map(|_| now + interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(16);

    fn target(x: f32) -> Target {
        Target {
            space: Space {
                pane: 1,
                pane_rect: [0, 0, 10, 4],
                placement: GridPlacement {
                    viewport: (100, 80),
                    origin: (0, 0),
                },
                cell_size: (10, 20),
                alternate_screen: false,
                scroll_offset: 0,
                shape: CursorShape::Block,
            },
            position: [x, 0.],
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
        assert_eq!(stopped.shown, [50., 0.]);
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
        alternate.space.alternate_screen = true;
        let rebased = reversed.sample(alternate, start + INTERVAL, INTERVAL);
        assert_eq!(rebased.position(), None);
        assert_eq!(rebased.shown, [90., 0.]);
        assert_eq!(rebased.deadline, None);
        alternate.position = [80., 0.];
        let next = rebased.sample(alternate, start + INTERVAL, INTERVAL);
        assert_eq!(next.position(), Some([88., 0.]));
    }

    #[test]
    fn vertical_caret_tracks_inside_history_and_rebases_when_the_viewport_scrolls() {
        let start = Instant::now();
        let mut up = target(10.);
        up.position[1] = 20.;
        up.space.scroll_offset = 13;
        let mut down = up;
        down.position[1] = 40.;

        let initial = Motion::default().sample(up, start, INTERVAL);
        let moving = initial.sample(down, start, INTERVAL);
        assert_eq!(moving.position(), Some([10., 24.]));
        let reversed = moving.sample(up, start + INTERVAL, INTERVAL);
        assert_eq!(reversed.position(), Some([10., 23.]));

        let mut scrolled = down;
        scrolled.space.scroll_offset += 1;
        let pinned = reversed.sample(scrolled, start + INTERVAL, INTERVAL);
        assert_eq!(pinned.position(), None);
        assert_eq!(pinned.shown, [10., 40.]);
        assert_eq!(pinned.deadline, None);
        scrolled.space.placement.origin.1 += 8;
        scrolled.position[1] += 8.;
        let moved = pinned.sample(scrolled, start + 2 * INTERVAL, INTERVAL);
        assert_eq!(moved.position(), None);
        assert_eq!(moved.shown, [10., 48.]);
    }
}
