use super::split_motion::{SplitAnimation, SplitFrame};
use laztty_core::Frame;
use laztty_render::GridPlacement;
use laztty_session::{PaneId, PanePlacement};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};

pub(crate) fn client_animations_enabled() -> bool {
    let mut enabled = 0i32;
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` writes a Win32 `BOOL` into `enabled`.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) != 0
            && enabled != 0
    }
}

pub(crate) struct SplitTransition {
    animation: SplitAnimation,
    layout: Vec<PanePlacement>,
    body: GridPlacement,
    cell: (u32, u32),
    duration: Duration,
    started: Option<Instant>,
    missed_present: bool,
    pub(crate) deadline: Option<Instant>,
}

impl super::Host {
    pub(super) fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1. / f64::from(self.refresh_rate))
    }

    pub(super) fn update_refresh_rate(&mut self, force: bool) {
        let monitor = self.window.current_monitor();
        if !force && self.monitor == monitor {
            return;
        }
        let hz = crate::gui::refresh_rate(monitor.as_ref());
        self.monitor = monitor;
        self.refresh_rate = hz;
        self.session
            .for_each(|session| session.set_output_refresh_rate(hz));
    }

    pub(super) fn present_panes(&mut self, frame: Frame) -> anyhow::Result<()> {
        self.check_split_layout();
        let split = self
            .split_transition
            .as_ref()
            .and_then(|motion| motion.sample(Instant::now()));
        let presented = self.paint_panes(frame, split.as_ref())?;
        let interval = self.frame_interval();
        SplitTransition::after_paint(
            &mut self.split_transition,
            &mut self.presented_split,
            split,
            Instant::now(),
            interval,
            presented,
        );
        Ok(())
    }
}

impl SplitTransition {
    pub(crate) fn after_paint(
        transition: &mut Option<Self>,
        displayed: &mut Option<SplitFrame>,
        frame: Option<SplitFrame>,
        now: Instant,
        interval: Duration,
        presented: bool,
    ) {
        if let Some(motion) = transition {
            if (frame.is_none() && presented) || (!presented && motion.missed_present) {
                *transition = None;
            } else {
                motion.schedule(now, interval, presented);
            }
        }
        if presented {
            *displayed = frame;
        }
    }

    pub(crate) fn new(
        before: &[PanePlacement],
        after: Vec<PanePlacement>,
        body: GridPlacement,
        cell: (u32, u32),
        presented: Option<&SplitFrame>,
        cards: bool,
        capture: impl FnMut(PaneId) -> Option<Frame>,
    ) -> Option<Self> {
        let closing = before.len() > after.len();
        let animation = if closing {
            SplitAnimation::close(before, &after, body, cell, presented, cards, capture)
        } else {
            SplitAnimation::new_with_cards(before, &after, body, cell, presented, cards, capture)
        }?;
        Some(Self {
            animation,
            duration: Duration::from_millis(if cards || closing { 140 } else { 180 }),
            layout: after,
            body,
            cell,
            started: None,
            missed_present: false,
            deadline: None,
        })
    }

    pub(crate) fn matches(
        &self,
        layout: &[PanePlacement],
        body: GridPlacement,
        cell: (u32, u32),
    ) -> bool {
        self.layout == layout && self.body == body && self.cell == cell
    }

    pub(crate) fn sample(&self, now: Instant) -> Option<SplitFrame> {
        let elapsed = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let t = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        (t < 1.).then(|| self.animation.sample(1. - (1. - t).powi(3)))
    }

    // Anchor the animation to its first visible frame. Spawning a shell or
    // preparing the first GPU frame can take longer than the transition.
    fn schedule(&mut self, now: Instant, interval: Duration, presented: bool) {
        self.missed_present = !presented;
        if presented {
            self.started.get_or_insert(now);
        }
        self.deadline = Some(now + interval);
    }
}
