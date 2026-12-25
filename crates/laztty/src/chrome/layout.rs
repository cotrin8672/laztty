//! Geometry, DPI scaling, and reveal animation state for window chrome.
use super::WindowButton;
use laztty_render::Renderer;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::POINT;

/// Title bar height, matching the native Windows 11 caption.
pub(super) const REVEAL_DIP: u32 = 32;
pub(super) const HOTZONE_DIP: u32 = 16;
/// Extra height that keeps an open title bar open while the pointer settles.
pub(super) const HYSTERESIS_DIP: u32 = 8;
pub(super) const DISMISS_DELAY: Duration = Duration::from_millis(200);
pub(super) const REVEAL_DURATION: Duration = Duration::from_millis(120);
pub(super) const SETTLE_LIMIT: Duration = Duration::from_millis(250);
/// Windows 11 caption button metrics: 46 DIP wide slots flush with the
/// window's top-right corner, as tall as the band.
pub(super) const BUTTON_WIDTH_DIP: u32 = 46;
pub(super) const BUTTONS: [WindowButton; 3] = [
    WindowButton::Minimize,
    WindowButton::Maximize,
    WindowButton::Close,
];

pub(super) fn dips(value: u32, dpi: u32) -> u32 {
    (value * dpi + 48) / 96
}

pub(super) fn buttons_width(button_width: u32) -> u32 {
    BUTTONS.len() as u32 * button_width
}

/// Reversible title bar progress from 0 (hidden) to 1 (open).
#[derive(Default)]
pub(super) struct Reveal {
    from: f32,
    to: f32,
    pub(super) start: Option<Instant>,
    pub(super) duration: Duration,
    pub(super) dismiss_at: Option<Instant>,
}

impl Reveal {
    pub(super) fn progress(&self, now: Instant) -> f32 {
        let Some(start) = self.start else {
            return self.to;
        };
        let t = if self.duration.is_zero() {
            1.
        } else {
            (now.saturating_duration_since(start).as_secs_f32() / self.duration.as_secs_f32())
                .clamp(0., 1.)
        };
        self.from + (self.to - self.from) * t * t * (3. - 2. * t)
    }

    pub(super) fn open(&self) -> bool {
        self.to > 0.5
    }

    /// Start from the displayed progress so a reversal never jumps.
    pub(super) fn animate_to(&mut self, open: bool, now: Instant, animate: bool) -> bool {
        let to = if open { 1. } else { 0. };
        if self.to == to {
            return false;
        }
        let from = self.progress(now);
        self.from = from;
        self.to = to;
        self.duration = if animate {
            REVEAL_DURATION.mul_f32((to - from).abs())
        } else {
            Duration::ZERO
        };
        self.start = Some(now);
        true
    }
}

/// Geometry of the painted frame, in client pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layout {
    pub(super) client: (u32, u32),
    pub(super) cell: (u32, u32),
    pub(super) band: u32,
    pub(super) hotzone: u32,
    pub(super) hold: u32,
    pub(super) offset: u32,
    /// Top of the clipped card aperture below the revealed title bar and its
    /// top gutter, in client pixels. Zero while the title bar is hidden.
    pub(super) aperture_top: u32,
    /// Left edge of the top title-bar overlay band, in client pixels. Starts
    /// past the sidebar so the sidebar keeps its own foreground plane.
    pub(super) bar_x: u32,
    pub(super) buttons_x: i32,
    pub(super) button_width: u32,
}

impl Layout {
    pub(super) fn new(renderer: &Renderer, client: (u32, u32), dpi: u32, offset: u32) -> Self {
        let cell = renderer.cell_size();
        let band = dips(REVEAL_DIP, dpi).max(cell.1);
        let bar_x = renderer.sidebar_width_for(client.0).min(client.0);
        // Like the native caption, Close meets the window's top-right corner;
        // DWM rounds that corner of its hover fill on a restored window.
        let button_width = dips(BUTTON_WIDTH_DIP, dpi);
        Self {
            client,
            cell,
            band,
            hotzone: dips(HOTZONE_DIP, dpi),
            hold: band + dips(HYSTERESIS_DIP, dpi),
            offset,
            aperture_top: renderer.chrome_aperture_top(),
            bar_x,
            buttons_x: client.0 as i32 - buttons_width(button_width) as i32,
            button_width,
        }
    }

    pub(super) fn bar_width(&self) -> u32 {
        self.client.0.saturating_sub(self.bar_x)
    }

    pub(super) fn in_bar(&self, point: POINT) -> bool {
        self.offset > 0
            && point.x >= self.bar_x as i32
            && u32::try_from(point.x).is_ok_and(|x| x < self.client.0)
            && u32::try_from(point.y).is_ok_and(|y| y < self.offset)
    }

    pub(super) fn covers(&self, point: POINT) -> bool {
        self.aperture_top > 0
            && point.x >= self.bar_x as i32
            && u32::try_from(point.x).is_ok_and(|x| x < self.client.0)
            && u32::try_from(point.y).is_ok_and(|y| y < self.aperture_top)
    }

    /// Buttons accept input only once fully revealed, never while sliding
    /// under a resting pointer.
    pub(super) fn button_at(&self, point: POINT) -> Option<WindowButton> {
        if self.offset < self.band || !self.in_bar(point) {
            return None;
        }
        let x = point.x - self.buttons_x;
        let width = self.button_width.max(1) as i32;
        if x < 0 {
            return None;
        }
        let index = usize::try_from(x / width).ok()?;
        BUTTONS.get(index).copied()
    }

    pub(super) fn in_zone(&self, point: POINT, zone: u32) -> bool {
        u32::try_from(point.x).is_ok_and(|x| x < self.client.0)
            && u32::try_from(point.y).is_ok_and(|y| y < zone)
    }
}
