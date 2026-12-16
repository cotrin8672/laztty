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
pub(super) const PILL_HEIGHT_DIP: u32 = 32;
pub(super) const PILL_GAP_DIP: u32 = 4;
pub(super) const PILL_PAD_X_DIP: u32 = 10;
pub(super) const CARD_MARGIN_DIP: u32 = 6;
pub(super) const ICON_WIDTH_DIP: u32 = 14;
pub(super) const ICON_HEIGHT_DIP: u32 = 11;
pub(super) const ICON_GAP_DIP: u32 = 8;
pub(super) const STATUS_DOT_DIP: u32 = 6;
pub(super) const STATUS_DOT_GAP_DIP: u32 = 8;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SidebarMetrics {
    pub(super) width: u32,
    pub(super) pill_height: u32,
    pub(super) gap: u32,
    pub(super) pad_x: u32,
    pub(super) icon_width: u32,
    pub(super) icon_height: u32,
    pub(super) icon_gap: u32,
    pub(super) rows: u16,
    pub(super) title_cols: u16,
    pub(super) dpi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SidebarLayout {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) pill_height: u32,
    pub(super) gap: u32,
    pub(super) pad_x: u32,
    pub(super) icon_width: u32,
    pub(super) icon_height: u32,
    pub(super) icon_gap: u32,
    pub(super) rows: u16,
    pub(super) title_cols: u16,
    pub(super) dpi: u32,
}

impl SidebarLayout {
    pub(super) fn stride(&self) -> u32 {
        self.pill_height + self.gap
    }

    pub(super) fn text_offset_x(&self) -> u32 {
        self.pad_x + self.icon_width + self.icon_gap
    }

    pub(super) fn text_offset_y(&self, cell_height: u32) -> u32 {
        self.pill_height.saturating_sub(cell_height) / 2
    }

    pub(super) fn metrics(&self) -> SidebarMetrics {
        SidebarMetrics {
            width: self.width,
            pill_height: self.pill_height,
            gap: self.gap,
            pad_x: self.pad_x,
            icon_width: self.icon_width,
            icon_height: self.icon_height,
            icon_gap: self.icon_gap,
            rows: self.rows,
            title_cols: self.title_cols,
            dpi: self.dpi,
        }
    }

    pub(super) fn row_at(&self, point: POINT, bottom: u32) -> Option<usize> {
        if point.x < self.x
            || point.x >= self.x + self.width as i32
            || point.y < self.y
            || point.y >= bottom as i32
        {
            return None;
        }
        let rel_y = u32::try_from(point.y - self.y).unwrap_or(0);
        let stride = self.stride().max(1);
        let row = (rel_y / stride) as usize;
        let in_row = rel_y % stride;
        (row < usize::from(self.rows) && in_row < self.pill_height).then_some(row)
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
    /// past the sidebar so both share the foreground plane while only the
    /// recessed terminal/card opening is covered.
    pub(super) bar_x: u32,
    /// Sidebar pills and titles, in client pixels.
    pub(super) sidebar: Option<SidebarLayout>,
    /// Where the cards end; sidebar rows clip here.
    pub(super) bottom: u32,
    pub(super) buttons_x: i32,
    pub(super) button_width: u32,
}

impl Layout {
    pub(super) fn new(renderer: &Renderer, client: (u32, u32), dpi: u32, offset: u32) -> Self {
        let cell = renderer.cell_size();
        let inset = renderer.card_inset();
        let band = dips(REVEAL_DIP, dpi).max(cell.1);
        let top = renderer.grid_placement().origin.1;
        let bottom = client.1.saturating_sub(inset);
        let cols = renderer.sidebar_columns_for(client.0);
        let bar_x = renderer.sidebar_width_for(client.0).min(client.0);
        let card_margin = if inset > 0 {
            dips(CARD_MARGIN_DIP, dpi).min(inset)
        } else {
            0
        };
        let sidebar_x = inset.saturating_sub(card_margin);
        let sidebar_top = top - card_margin as i32;
        let width = u32::from(cols) * cell.0 + card_margin;
        let pill_height = dips(PILL_HEIGHT_DIP, dpi).max(cell.1 + dips(8, dpi));
        let gap = dips(PILL_GAP_DIP, dpi);
        let pad_x = dips(PILL_PAD_X_DIP, dpi);
        let icon_width = dips(ICON_WIDTH_DIP, dpi);
        let icon_height = dips(ICON_HEIGHT_DIP, dpi);
        let icon_gap = dips(ICON_GAP_DIP, dpi);
        let dot_reserve = dips(STATUS_DOT_DIP + STATUS_DOT_GAP_DIP, dpi);
        let stride = pill_height + gap;
        let available =
            u32::try_from((i64::from(bottom) - i64::from(sidebar_top)).max(0)).unwrap_or(0);
        let rows = (available + gap) / stride.max(1);
        let text_x = pad_x + icon_width + icon_gap;
        let title_cols = width.saturating_sub(text_x + pad_x + dot_reserve) / cell.0.max(1);
        let sidebar = (cols > 0 && rows > 0 && title_cols > 0).then_some(SidebarLayout {
            x: sidebar_x as i32,
            y: sidebar_top,
            width,
            pill_height,
            gap,
            pad_x,
            icon_width,
            icon_height,
            icon_gap,
            rows: rows.min(u32::from(u16::MAX)) as u16,
            title_cols: title_cols.min(u32::from(u16::MAX)) as u16,
            dpi,
        });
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
            sidebar,
            bottom,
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

    pub(super) fn sidebar_row(&self, point: POINT) -> Option<usize> {
        if self.covers(point) {
            return None;
        }
        self.sidebar?.row_at(point, self.bottom)
    }

    pub(super) fn in_zone(&self, point: POINT, zone: u32) -> bool {
        u32::try_from(point.x).is_ok_and(|x| x < self.client.0)
            && u32::try_from(point.y).is_ok_and(|y| y < zone)
    }
}
