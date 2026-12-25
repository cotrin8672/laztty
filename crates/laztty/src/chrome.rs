//! Window chrome: the title bar and caption buttons revealed at the top edge.
//!
//! The reveal draws a foreground mask band over the top of the terminal area
//! instead of shifting or resizing the grid, so terminal cards, splits, and
//! the PTY stay fixed throughout the animation. Hit testing reads the layout
//! of the last painted frame. Shapes are rebuilt only when their inputs
//! change; the renderer keeps each layer's GPU resources.
mod layout;
mod title_bar;
mod win32;

use layout::{DISMISS_DELAY, Layout, REVEAL_DIP, Reveal, SETTLE_LIMIT, buttons_width, dips};
use laztty_render::{ChromeLayer, ChromePlacement, Renderer};
use laztty_terminal_api::Rgb;
use std::time::{Duration, Instant};
use title_bar::{ButtonsKey, button_shapes, title_bar_shapes};
use windows_sys::Win32::Foundation::POINT;

pub(crate) use win32::{cursor_in_client, press_window_button};

#[cfg(test)]
use {
    layout::REVEAL_DURATION,
    laztty_render::ChromeShape,
    title_bar::{BUTTON_HOVER_ALPHA, CLOSE_HOVER, CLOSE_HOVER_ICON},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChromeHit {
    Button(WindowButton),
}

pub(crate) struct ChromeFrame {
    pub foreground: Rgb,
    pub dpi: u32,
    pub maximized: bool,
    /// Undecorated and not fullscreen: the title bar replaces the native caption.
    pub title_bar: bool,
    pub animate: bool,
}

#[derive(Default)]
pub(crate) struct WindowChrome {
    reveal: Reveal,
    layout: Option<Layout>,
    last_paint: Option<Instant>,
    title_bar_key: Option<(u32, u32)>,
    buttons_key: Option<ButtonsKey>,
    hover: Option<WindowButton>,
    pressed: Option<WindowButton>,
    title_bar: bool,
    animate: bool,
}

impl WindowChrome {
    /// Set the top overlay height for this frame and place the chrome layers.
    pub(crate) fn paint(
        &mut self,
        renderer: &mut Renderer,
        client: (u32, u32),
        frame: ChromeFrame,
        now: Instant,
    ) {
        self.title_bar = frame.title_bar;
        self.animate = frame.animate;
        if !frame.title_bar {
            self.reset_title_bar();
        }
        let band = dips(REVEAL_DIP, frame.dpi).max(renderer.cell_size().1);
        #[expect(
            clippy::cast_sign_loss,
            reason = "reveal progress and band are non-negative"
        )]
        let offset = (self.reveal.progress(now) * band as f32).round() as u32;
        renderer.set_chrome_overlay(offset);
        let layout = Layout::new(renderer, client, frame.dpi, offset);
        self.place_title_bar(renderer, &layout);
        let buttons = (offset > 0).then(|| {
            let key = ButtonsKey {
                hover: self.hover,
                maximized: frame.maximized,
                foreground: frame.foreground,
                width: layout.button_width,
                band: layout.band,
                dpi: frame.dpi,
            };
            if self.buttons_key != Some(key) {
                renderer.set_chrome_shapes(ChromeLayer::TitleButtons, button_shapes(key));
                self.buttons_key = Some(key);
            }
            let clip_x = u32::try_from(layout.buttons_x.max(layout.bar_x as i32).max(0))
                .unwrap_or(0)
                .min(layout.client.0);
            let clip_right = u32::try_from(
                i64::from(layout.buttons_x) + i64::from(buttons_width(layout.button_width) as i32),
            )
            .unwrap_or(0)
            .clamp(clip_x, layout.client.0);
            ChromePlacement {
                // The buttons rest where the open bar shows them; the reveal
                // only uncovers them as the card edge moves down past them.
                origin: (layout.buttons_x, 0),
                clip: [clip_x, 0, clip_right - clip_x, offset],
            }
        });
        renderer.place_chrome(ChromeLayer::TitleButtons, buttons);
        self.layout = Some(layout);
        self.last_paint = Some(now);
    }

    fn place_title_bar(&mut self, renderer: &mut Renderer, layout: &Layout) {
        let width = layout.bar_width();
        if layout.offset == 0 || width == 0 {
            renderer.place_chrome(ChromeLayer::TitleBar, None);
            return;
        }
        let key = (width, layout.band);
        if self.title_bar_key != Some(key) {
            renderer.set_chrome_shapes(ChromeLayer::TitleBar, title_bar_shapes(width, layout.band));
            self.title_bar_key = Some(key);
        }
        renderer.place_chrome(
            ChromeLayer::TitleBar,
            Some(ChromePlacement {
                origin: (layout.bar_x as i32, 0),
                clip: [layout.bar_x, 0, width, layout.offset],
            }),
        );
    }

    pub(crate) fn hit(&self, point: POINT) -> Option<ChromeHit> {
        let layout = self.layout.as_ref()?;
        layout.button_at(point).map(ChromeHit::Button)
    }

    /// The revealed title bar around the buttons drags the window like a caption.
    pub(crate) fn caption_contains(&self, point: POINT) -> bool {
        self.layout
            .as_ref()
            .is_some_and(|layout| layout.in_bar(point) && layout.button_at(point).is_none())
    }

    /// Whether `point` is on the fully revealed Maximize button. The window
    /// reports it as `HTMAXBUTTON` so Windows 11 shows its snap layouts.
    pub(crate) fn maximize_contains(&self, point: POINT) -> bool {
        self.layout
            .as_ref()
            .is_some_and(|layout| layout.button_at(point) == Some(WindowButton::Maximize))
    }

    /// Whether `point` lies under the foreground top title-bar overlay band.
    pub(crate) fn covers(&self, point: POINT) -> bool {
        self.layout
            .as_ref()
            .is_some_and(|layout| layout.covers(point))
    }

    /// Track a client-relative pointer, or `None` after it leaves the client or
    /// non-client area, or while a drag owns it. Returns true when a frame is due.
    pub(crate) fn pointer_moved(&mut self, point: Option<POINT>, now: Instant) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        if !self.title_bar {
            return false;
        }
        let hover = point.and_then(|point| layout.button_at(point));
        let mut changed = std::mem::replace(&mut self.hover, hover) != hover;
        let zone = if self.reveal.open() {
            layout.hold
        } else {
            layout.hotzone
        };
        if point.is_some_and(|point| layout.in_zone(point, zone)) {
            self.reveal.dismiss_at = None;
            changed |= self.reveal.animate_to(true, now, self.animate);
        } else if self.reveal.open() && self.reveal.dismiss_at.is_none() {
            self.reveal.dismiss_at = Some(now + DISMISS_DELAY);
        }
        changed
    }

    pub(crate) fn press(&mut self, button: WindowButton) {
        self.pressed = Some(button);
    }

    /// Drop a held button without activating it, e.g. after capture or focus
    /// loss. The pointer is unknown, so an open bar schedules its dismissal;
    /// the due tick still keeps it open while the cursor is over it.
    pub(crate) fn cancel_press(&mut self, now: Instant) -> bool {
        if self.pressed.take().is_none() {
            return false;
        }
        self.pointer_moved(None, now)
    }

    /// End a button gesture at `point`, or `None` when the pointer position is
    /// unknown (treated as outside). Hover and the dismissal follow the
    /// release, since a due tick skipped the dismissal while the button was
    /// held and no further move may arrive. Returns the button to activate
    /// when released over it.
    pub(crate) fn release(
        &mut self,
        point: Option<POINT>,
        now: Instant,
    ) -> Option<Option<WindowButton>> {
        let pressed = self.pressed.take()?;
        let hit = point.and_then(|point| self.hit(point));
        self.pointer_moved(point, now);
        Some((hit == Some(ChromeHit::Button(pressed))).then_some(pressed))
    }

    pub(crate) fn pressing(&self) -> bool {
        self.pressed.is_some()
    }

    fn reset_title_bar(&mut self) {
        self.reveal = Reveal::default();
        self.hover = None;
        self.pressed = None;
    }

    /// Forget the open title bar, e.g. while minimized.
    pub(crate) fn reset(&mut self) {
        self.reset_title_bar();
    }

    fn target_offset(&self, now: Instant) -> Option<u32> {
        let layout = self.layout.as_ref()?;
        #[expect(
            clippy::cast_sign_loss,
            reason = "reveal progress and band are non-negative"
        )]
        Some((self.reveal.progress(now) * layout.band as f32).round() as u32)
    }

    /// Frames remain due until one shows the final offset. A window that is not
    /// painted, such as a minimized one, stops asking shortly after the end.
    fn moving(&self, now: Instant) -> bool {
        let Some(end) = self.reveal.start.map(|start| start + self.reveal.duration) else {
            return false;
        };
        now < end
            || (now < end + SETTLE_LIMIT
                && self
                    .layout
                    .as_ref()
                    .zip(self.target_offset(now))
                    .is_some_and(|(layout, offset)| layout.offset != offset))
    }

    /// Advance the animation and the dismissal. `cursor` reads the pointer in
    /// client coordinates when the dismissal is due.
    pub(crate) fn tick(&mut self, now: Instant, cursor: impl FnOnce() -> Option<POINT>) -> bool {
        let mut redraw = self.moving(now);
        if self.reveal.dismiss_at.is_some_and(|at| at <= now) {
            self.reveal.dismiss_at = None;
            let holding = self.pressed.is_some()
                || self.layout.as_ref().is_some_and(|layout| {
                    cursor().is_some_and(|point| layout.in_zone(point, layout.hold))
                });
            // While held, the release or cancellation re-arms the dismissal.
            if !holding {
                self.hover = None;
                redraw |= self.reveal.animate_to(false, now, self.animate);
            }
        }
        redraw
    }

    /// The next frame follows the last painted one; idle chrome has no deadline.
    pub(crate) fn deadline(&self, now: Instant, frame_interval: Duration) -> Option<Instant> {
        let frame = self
            .moving(now)
            .then(|| self.last_paint.map_or(now, |paint| paint + frame_interval));
        frame.into_iter().chain(self.reveal.dismiss_at).min()
    }
}

#[cfg(test)]
mod tests;
