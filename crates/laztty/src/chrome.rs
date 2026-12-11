//! Window chrome on the backdrop, outside the pane cards: the tab sidebar and
//! the title bar that the top edge reveals with the window buttons.
//!
//! The reveal draws a foreground mask band over the top of the terminal area
//! instead of shifting or resizing the grid, so terminal cards, splits,
//! sidebar rows, and the PTY stay fixed throughout the animation. Hit testing
//! reads the layout of the last painted frame. Cells and shapes are rebuilt
//! only when their inputs change; the renderer keeps each layer's GPU
//! resources.
use crate::{
    cell_row::{Row, blank},
    status_line::{StatusLineOptions, TabLabel, shorten, tab_title},
};
use laztty_core::{Cell, ProgressState, Rgb};
use laztty_render::{ChromeCells, ChromeLayer, ChromePlacement, ChromeShape, Renderer};
use std::{
    collections::HashMap,
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_CLOSE},
};
use winit::window::Window;

/// Title bar height, matching the native Windows 11 caption.
const REVEAL_DIP: u32 = 32;
const HOTZONE_DIP: u32 = 16;
/// Extra height that keeps an open title bar open while the pointer settles.
const HYSTERESIS_DIP: u32 = 8;
const DISMISS_DELAY: Duration = Duration::from_millis(200);
const REVEAL_DURATION: Duration = Duration::from_millis(120);
const SETTLE_LIMIT: Duration = Duration::from_millis(250);
/// Windows 11 caption button metrics: 46 DIP wide slots flush with the
/// window's top-right corner, as tall as the band, with 10 DIP glyphs.
const BUTTON_WIDTH_DIP: u32 = 46;
const BUTTON_ICON_DIP: f32 = 10.;
/// The caption hover fill (`SubtleFillColorSecondary`) over the backdrop.
const BUTTON_HOVER_ALPHA: f32 = 0.08;
const BUTTONS: [WindowButton; 3] = [
    WindowButton::Minimize,
    WindowButton::Maximize,
    WindowButton::Close,
];
const PILL_HEIGHT_DIP: u32 = 32;
const PILL_GAP_DIP: u32 = 4;
const PILL_PAD_X_DIP: u32 = 10;
const PILL_RADIUS_DIP: f32 = 8.;
const CARD_MARGIN_DIP: u32 = 6;
const ICON_WIDTH_DIP: u32 = 14;
const ICON_HEIGHT_DIP: u32 = 11;
const ICON_GAP_DIP: u32 = 8;
const STATUS_DOT_DIP: u32 = 6;
const STATUS_DOT_GAP_DIP: u32 = 8;
const SELECTED_PILL_ALPHA: f32 = 0.10;
const SELECTED_BORDER_ALPHA: f32 = 0.14;
const HOVER_PILL_ALPHA: f32 = 0.05;
const HOVER_BORDER_ALPHA: f32 = 0.06;
const STATUS_OK: Rgb = Rgb {
    r: 142,
    g: 219,
    b: 180,
};
const STATUS_PAUSED: Rgb = Rgb {
    r: 249,
    g: 226,
    b: 175,
};
const STATUS_ERROR: Rgb = Rgb {
    r: 243,
    g: 139,
    b: 168,
};
const CLOSE_HOVER: Rgb = Rgb {
    r: 196,
    g: 43,
    b: 28,
};
const CLOSE_HOVER_ICON: Rgb = Rgb {
    r: 255,
    g: 255,
    b: 255,
};

fn dips(value: u32, dpi: u32) -> u32 {
    (value * dpi + 48) / 96
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChromeHit {
    Tab(usize),
    Button(WindowButton),
}

pub(crate) struct ChromeFrame<'a> {
    pub tabs: &'a [TabLabel],
    pub options: StatusLineOptions,
    pub foreground: Rgb,
    pub dpi: u32,
    pub maximized: bool,
    /// Undecorated and not fullscreen: the title bar replaces the native caption.
    pub title_bar: bool,
    pub animate: bool,
}

/// Reversible title bar progress from 0 (hidden) to 1 (open).
#[derive(Default)]
struct Reveal {
    from: f32,
    to: f32,
    start: Option<Instant>,
    duration: Duration,
    dismiss_at: Option<Instant>,
}

impl Reveal {
    fn progress(&self, now: Instant) -> f32 {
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

    fn open(&self) -> bool {
        self.to > 0.5
    }

    /// Start from the displayed progress so a reversal never jumps.
    fn animate_to(&mut self, open: bool, now: Instant, animate: bool) -> bool {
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
struct SidebarMetrics {
    width: u32,
    pill_height: u32,
    gap: u32,
    pad_x: u32,
    icon_width: u32,
    icon_height: u32,
    icon_gap: u32,
    rows: u16,
    title_cols: u16,
    dpi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SidebarLayout {
    x: i32,
    y: i32,
    width: u32,
    pill_height: u32,
    gap: u32,
    pad_x: u32,
    icon_width: u32,
    icon_height: u32,
    icon_gap: u32,
    rows: u16,
    title_cols: u16,
    dpi: u32,
}

impl SidebarLayout {
    fn stride(&self) -> u32 {
        self.pill_height + self.gap
    }

    fn text_offset_x(&self) -> u32 {
        self.pad_x + self.icon_width + self.icon_gap
    }

    fn text_offset_y(&self, cell_height: u32) -> u32 {
        self.pill_height.saturating_sub(cell_height) / 2
    }

    fn metrics(&self) -> SidebarMetrics {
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

    fn row_at(&self, point: POINT, bottom: u32) -> Option<usize> {
        if point.x < self.x
            || point.x >= self.x + self.width as i32
            || point.y < self.y
            || point.y >= bottom as i32
        {
            return None;
        }
        let rel_y = (point.y - self.y) as u32;
        let stride = self.stride().max(1);
        let row = (rel_y / stride) as usize;
        let in_row = rel_y % stride;
        (row < usize::from(self.rows) && in_row < self.pill_height).then_some(row)
    }
}

/// Geometry of the painted frame, in client pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    client: (u32, u32),
    cell: (u32, u32),
    band: u32,
    hotzone: u32,
    hold: u32,
    offset: u32,
    /// Top of the clipped card aperture below the revealed title bar and its
    /// top gutter, in client pixels. Zero while the title bar is hidden.
    aperture_top: u32,
    /// Left edge of the top title-bar overlay band, in client pixels. Starts
    /// past the sidebar so both share the foreground plane while only the
    /// recessed terminal/card opening is covered.
    bar_x: u32,
    /// Sidebar pills and titles, in client pixels.
    sidebar: Option<SidebarLayout>,
    /// Where the cards end; sidebar rows clip here.
    bottom: u32,
    buttons_x: i32,
    button_width: u32,
}

impl Layout {
    fn new(renderer: &Renderer, client: (u32, u32), dpi: u32, offset: u32) -> Self {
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
        let available = (bottom as i32 - sidebar_top).max(0) as u32;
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

    fn bar_width(&self) -> u32 {
        self.client.0.saturating_sub(self.bar_x)
    }

    fn in_bar(&self, point: POINT) -> bool {
        self.offset > 0
            && point.x >= self.bar_x as i32
            && (point.x as u32) < self.client.0
            && point.y >= 0
            && (point.y as u32) < self.offset
    }

    fn covers(&self, point: POINT) -> bool {
        self.aperture_top > 0
            && point.x >= self.bar_x as i32
            && (point.x as u32) < self.client.0
            && point.y >= 0
            && (point.y as u32) < self.aperture_top
    }

    /// Buttons accept input only once fully revealed, never while sliding
    /// under a resting pointer.
    fn button_at(&self, point: POINT) -> Option<WindowButton> {
        if self.offset < self.band || !self.in_bar(point) {
            return None;
        }
        let x = point.x - self.buttons_x;
        let width = self.button_width.max(1) as i32;
        (x >= 0)
            .then(|| BUTTONS.get((x / width) as usize).copied())
            .flatten()
    }

    fn sidebar_row(&self, point: POINT) -> Option<usize> {
        if self.covers(point) {
            return None;
        }
        self.sidebar?.row_at(point, self.bottom)
    }

    fn in_zone(&self, point: POINT, zone: u32) -> bool {
        point.x >= 0 && (point.x as u32) < self.client.0 && point.y >= 0 && (point.y as u32) < zone
    }
}

fn buttons_width(button_width: u32) -> u32 {
    BUTTONS.len() as u32 * button_width
}

/// Inputs of the window button shapes; they are rebuilt only when it changes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ButtonsKey {
    hover: Option<WindowButton>,
    maximized: bool,
    foreground: Rgb,
    width: u32,
    band: u32,
    dpi: u32,
}

#[derive(PartialEq)]
struct SidebarKey {
    tabs: Vec<TabLabel>,
    metrics: SidebarMetrics,
    cell: (u32, u32),
    options: StatusLineOptions,
    foreground: Rgb,
    hovered_tab: Option<usize>,
}

#[derive(Default)]
pub(crate) struct WindowChrome {
    reveal: Reveal,
    layout: Option<Layout>,
    last_paint: Option<Instant>,
    tab_rows: Vec<usize>,
    sidebar_key: Option<SidebarKey>,
    title_bar_key: Option<(u32, u32)>,
    buttons_key: Option<ButtonsKey>,
    hover: Option<WindowButton>,
    hovered_tab: Option<usize>,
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
        frame: ChromeFrame<'_>,
        now: Instant,
    ) {
        self.title_bar = frame.title_bar;
        self.animate = frame.animate;
        if !frame.title_bar {
            self.reset_title_bar();
        }
        let band = dips(REVEAL_DIP, frame.dpi).max(renderer.cell_size().1);
        let offset = (self.reveal.progress(now) * band as f32).round() as u32;
        renderer.set_chrome_overlay(offset);
        let layout = Layout::new(renderer, client, frame.dpi, offset);
        self.place_sidebar(
            renderer,
            &layout,
            frame.tabs,
            frame.options,
            frame.foreground,
        );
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
            let clip_x = layout.buttons_x.max(layout.bar_x as i32).max(0) as u32;
            let clip_right = (layout.buttons_x + buttons_width(layout.button_width) as i32)
                .clamp(clip_x as i32, layout.client.0 as i32) as u32;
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

    fn place_sidebar(
        &mut self,
        renderer: &mut Renderer,
        layout: &Layout,
        tabs: &[TabLabel],
        options: StatusLineOptions,
        foreground: Rgb,
    ) {
        let Some(sidebar) = layout.sidebar.filter(|_| !tabs.is_empty()) else {
            self.tab_rows.clear();
            self.sidebar_key = None;
            renderer.place_chrome(ChromeLayer::Sidebar, None);
            return;
        };
        let metrics = sidebar.metrics();
        let stale = self.sidebar_key.as_ref().is_none_or(|key| {
            key.metrics != metrics
                || key.cell != layout.cell
                || key.options != options
                || key.foreground != foreground
                || key.hovered_tab != self.hovered_tab
                || key.tabs != tabs
        });
        if stale {
            let (cells, tab_rows) = sidebar_cells(
                tabs,
                sidebar.title_cols,
                sidebar.rows,
                options,
                foreground,
                self.hovered_tab,
            );
            let shapes = sidebar_shapes(tabs, sidebar, foreground, self.hovered_tab);
            self.tab_rows = tab_rows;
            self.sidebar_key = Some(SidebarKey {
                tabs: tabs.to_vec(),
                metrics,
                cell: layout.cell,
                options,
                foreground,
                hovered_tab: self.hovered_tab,
            });
            renderer.set_chrome_shapes(ChromeLayer::Sidebar, shapes);
            if !self.tab_rows.is_empty() {
                renderer.set_chrome_cells(
                    ChromeLayer::Sidebar,
                    ChromeCells {
                        cols: sidebar.title_cols,
                        rows: self.tab_rows.len() as u16,
                        offset: (
                            sidebar.text_offset_x() as i32,
                            sidebar.text_offset_y(layout.cell.1) as i32,
                        ),
                        row_stride: sidebar.stride(),
                        cells,
                    },
                );
            }
        }
        renderer.place_chrome(
            ChromeLayer::Sidebar,
            (!self.tab_rows.is_empty()).then_some(ChromePlacement {
                origin: (sidebar.x, sidebar.y),
                clip: [sidebar.x.max(0) as u32, 0, sidebar.width, layout.bottom],
            }),
        );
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
        if let Some(button) = layout.button_at(point) {
            return Some(ChromeHit::Button(button));
        }
        let row = layout.sidebar_row(point)?;
        self.tab_rows.get(row).map(|&tab| ChromeHit::Tab(tab))
    }

    pub(crate) fn tab_at(&self, point: POINT) -> Option<usize> {
        match self.hit(point)? {
            ChromeHit::Tab(tab) => Some(tab),
            ChromeHit::Button(_) => None,
        }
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
        let hovered_tab = point
            .and_then(|point| layout.sidebar_row(point))
            .and_then(|row| self.tab_rows.get(row).copied());
        let mut changed = std::mem::replace(&mut self.hovered_tab, hovered_tab) != hovered_tab;
        if !self.title_bar {
            return changed;
        }
        let hover = point.and_then(|point| layout.button_at(point));
        changed |= std::mem::replace(&mut self.hover, hover) != hover;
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

    /// Forget the open title bar and sidebar hover, e.g. while minimized.
    pub(crate) fn reset(&mut self) {
        self.reset_title_bar();
        self.hovered_tab = None;
    }

    fn target_offset(&self, now: Instant) -> Option<u32> {
        let layout = self.layout.as_ref()?;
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

/// The pointer in client coordinates, read directly from Windows.
pub(crate) fn cursor_in_client(hwnd: HWND) -> Option<POINT> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid out-pointer and `hwnd` is the live window handle.
    unsafe { GetCursorPos(&mut point) != 0 && ScreenToClient(hwnd, &mut point) != 0 }
        .then_some(point)
}

/// Run a window button. Close goes through `WM_CLOSE`, the same graceful
/// path as Alt+F4 and the taskbar.
pub(crate) fn press_window_button(window: &Window, hwnd: HWND, button: WindowButton) {
    match button {
        WindowButton::Minimize => window.set_minimized(true),
        WindowButton::Maximize => window.set_maximized(!window.is_maximized()),
        WindowButton::Close => {
            // SAFETY: `hwnd` is the live window handle; posting `WM_CLOSE` requires no payload pointers.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
    }
}

/// The sidebar title: SSH host and program status when present, else the
/// launch program and directory. Per-tab terminal titles are not part of the
/// session labels, so titles that would display identically within `limit`
/// columns take the tab number, shortening the base title to leave room for it.
fn sidebar_titles(tabs: &[TabLabel], options: StatusLineOptions, limit: usize) -> Vec<String> {
    let titles: Vec<String> = tabs
        .iter()
        .map(|tab| {
            if tab.ssh_host.is_some() || tab.program_status.is_some() {
                return tab_title(tab).into_owned();
            }
            let directory = shorten(
                &tab_title(tab),
                usize::from(options.directory_max_width.get()),
            );
            let program = Path::new(&tab.program)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if program.is_empty() {
                directory
            } else {
                format!("{program} · {directory}")
            }
        })
        .collect();
    let shown: Vec<String> = titles.iter().map(|title| shorten(title, limit)).collect();
    let mut counts = HashMap::<&str, usize>::with_capacity(shown.len());
    for display in &shown {
        *counts.entry(display.as_str()).or_default() += 1;
    }
    shown
        .iter()
        .zip(&titles)
        .zip(tabs)
        .map(|((display, title), tab)| {
            if counts[display.as_str()] < 2 {
                return display.clone();
            }
            let suffix = format!(" {}", tab.index + 1);
            let base = shorten(title, limit.saturating_sub(suffix.len()));
            shorten(&format!("{base}{suffix}"), limit)
        })
        .collect()
}

fn visible_range(tabs: &[TabLabel], rows: u16) -> Range<usize> {
    let visible = usize::from(rows).min(tabs.len());
    if visible == 0 {
        return 0..0;
    }
    let active = tabs.iter().position(|tab| tab.active).unwrap_or(0);
    let first = active.saturating_sub(visible - 1).min(tabs.len() - visible);
    first..first + visible
}

fn mix_rgb(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let mix = |a: u8, b: u8| {
        (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
            .round()
            .clamp(0., 255.) as u8
    };
    Rgb {
        r: mix(from.r, to.r),
        g: mix(from.g, to.g),
        b: mix(from.b, to.b),
    }
}

/// One row per visible tab: regular title text in neutral theme foreground,
/// transparent over the backdrop and pill shapes. With more tabs than rows,
/// the visible window keeps the active tab in view.
fn sidebar_cells(
    tabs: &[TabLabel],
    title_cols: u16,
    rows: u16,
    options: StatusLineOptions,
    foreground: Rgb,
    hovered_tab: Option<usize>,
) -> (Vec<Cell>, Vec<usize>) {
    let range = visible_range(tabs, rows);
    let cols = usize::from(title_cols);
    if range.is_empty() || cols == 0 {
        return (Vec::new(), Vec::new());
    }
    let titles = sidebar_titles(tabs, options, cols);
    let mut cells = Vec::with_capacity(cols * range.len());
    let mut visible_rows = Vec::with_capacity(range.len());
    for (tab, title) in tabs[range.clone()].iter().zip(&titles[range]) {
        let fg = if tab.active {
            foreground
        } else if hovered_tab == Some(tab.index) {
            mix_rgb(options.background, foreground, 0.88)
        } else {
            mix_rgb(options.background, foreground, 0.72)
        };
        let mut line = Row {
            cells: vec![blank(fg, options.background, true); cols],
            pos: 0,
        };
        line.push(title, fg, options.background, false);
        cells.extend(line.cells);
        visible_rows.push(tab.index);
    }
    (cells, visible_rows)
}

fn tab_status_color(tab: &TabLabel) -> Option<Rgb> {
    if let Some(progress) = tab.progress {
        return match progress.state {
            ProgressState::Error => Some(STATUS_ERROR),
            ProgressState::Paused => Some(STATUS_PAUSED),
            ProgressState::Normal | ProgressState::Indeterminate => Some(STATUS_OK),
        };
    }
    tab.program_status.as_deref().map(|status| {
        let lower = status.to_ascii_lowercase();
        if lower.contains("error") || lower.contains("fail") {
            STATUS_ERROR
        } else if lower.contains("block") || lower.contains("pause") || lower.contains("wait") {
            STATUS_PAUSED
        } else {
            STATUS_OK
        }
    })
}

/// Antialiased rounded-rect glass tab chips (selected and subtler hover with
/// 1px specular borders), a small neutral outline terminal icon, and an
/// optional right-aligned status dot per visible row.
fn sidebar_shapes(
    tabs: &[TabLabel],
    sidebar: SidebarLayout,
    foreground: Rgb,
    hovered_tab: Option<usize>,
) -> Vec<ChromeShape> {
    let range = visible_range(tabs, sidebar.rows);
    if range.is_empty() || sidebar.title_cols == 0 {
        return Vec::new();
    }
    let pill_h = sidebar.pill_height as f32;
    let width = sidebar.width as f32;
    let stride = sidebar.stride() as f32;
    let ix = sidebar.pad_x as f32;
    let iw = sidebar.icon_width as f32;
    let ih = sidebar.icon_height as f32;
    let scale = sidebar.dpi as f32 / 96.0;
    let stroke = (1.25 * scale).max(1.0);
    let border_stroke = scale.max(1.0);
    let pill_radius = (PILL_RADIUS_DIP * scale).min(pill_h * 0.5);
    let icon_radius = 2.0 * scale;
    let dot_size = dips(STATUS_DOT_DIP, sidebar.dpi) as f32;
    let mut shapes = Vec::with_capacity(range.len() * 7);
    for (row, tab) in tabs[range].iter().enumerate() {
        let row_y = row as f32 * stride;
        let hovered = !tab.active && hovered_tab == Some(tab.index);
        if tab.active || hovered {
            shapes.push(ChromeShape::Box {
                rect: [0., row_y, width, pill_h],
                radius: pill_radius,
                stroke: 0.,
                color: foreground,
                alpha: if tab.active {
                    SELECTED_PILL_ALPHA
                } else {
                    HOVER_PILL_ALPHA
                },
            });
            shapes.push(ChromeShape::Box {
                rect: [0., row_y, width, pill_h],
                radius: pill_radius,
                stroke: border_stroke,
                color: foreground,
                alpha: if tab.active {
                    SELECTED_BORDER_ALPHA
                } else {
                    HOVER_BORDER_ALPHA
                },
            });
        }
        let icon_alpha = if tab.active {
            1.0
        } else if hovered {
            0.72
        } else {
            0.55
        };
        let iy = row_y + (pill_h - ih) * 0.5;
        shapes.push(ChromeShape::Box {
            rect: [ix, iy, iw, ih],
            radius: icon_radius,
            stroke,
            color: foreground,
            alpha: icon_alpha,
        });
        shapes.push(ChromeShape::Line {
            from: [ix + iw * 0.28, iy + ih * 0.34],
            to: [ix + iw * 0.46, iy + ih * 0.52],
            width: stroke,
            color: foreground,
            alpha: icon_alpha,
        });
        shapes.push(ChromeShape::Line {
            from: [ix + iw * 0.46, iy + ih * 0.52],
            to: [ix + iw * 0.28, iy + ih * 0.70],
            width: stroke,
            color: foreground,
            alpha: icon_alpha,
        });
        shapes.push(ChromeShape::Line {
            from: [ix + iw * 0.56, iy + ih * 0.68],
            to: [ix + iw * 0.74, iy + ih * 0.68],
            width: stroke,
            color: foreground,
            alpha: icon_alpha,
        });
        if let Some(status_color) = tab_status_color(tab) {
            let dx = width - ix - dot_size;
            let dy = row_y + (pill_h - dot_size) * 0.5;
            shapes.push(ChromeShape::Box {
                rect: [dx, dy, dot_size, dot_size],
                radius: dot_size * 0.5,
                stroke: 0.,
                color: status_color,
                alpha: if tab.active { 0.95 } else { 0.75 },
            });
        }
    }
    shapes
}

/// Swapchain backdrop band drawn above terminal cards and images, and under the
/// caption buttons, clipped to the current reveal height.
fn title_bar_shapes(width: u32, height: u32) -> Vec<ChromeShape> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    vec![ChromeShape::Backdrop {
        rect: [0., 0., width as f32, height as f32],
    }]
}

/// The Windows 11 caption buttons: Segoe Fluent `ChromeMinimize`,
/// `ChromeMaximize`, `ChromeRestore`, and `ChromeClose` glyphs drawn as 1 DIP
/// strokes in the theme foreground, one `width` x `band` slot per button,
/// relative to the layer origin. Hover fills the whole slot, red for Close.
fn button_shapes(key: ButtonsKey) -> Vec<ChromeShape> {
    let scale = key.dpi as f32 / 96.;
    let (w, h) = (key.width as f32, key.band as f32);
    let size = (BUTTON_ICON_DIP * scale).round();
    let half = size * 0.5;
    let stroke = scale.max(1.);
    // Centre odd-width strokes on a pixel so they stay crisp.
    let snap = |v: f32| v.floor() + 0.5 * (stroke.round() as u32 % 2) as f32;
    let mut shapes = Vec::with_capacity(BUTTONS.len() * 3);
    for (index, button) in BUTTONS.into_iter().enumerate() {
        let x = index as f32 * w;
        let mut icon = key.foreground;
        if key.hover == Some(button) {
            let (color, alpha) = if button == WindowButton::Close {
                icon = CLOSE_HOVER_ICON;
                (CLOSE_HOVER, 1.)
            } else {
                (key.foreground, BUTTON_HOVER_ALPHA)
            };
            shapes.push(ChromeShape::Box {
                rect: [x, 0., w, h],
                radius: 0.,
                stroke: 0.,
                color,
                alpha,
            });
        }
        let alpha = 1.;
        let line = |from: [f32; 2], to: [f32; 2]| ChromeShape::Line {
            from,
            to,
            width: stroke,
            color: icon,
            alpha,
        };
        let outline = |left: f32, top: f32, side: f32| ChromeShape::Box {
            rect: [left, top, side, side],
            radius: scale,
            stroke,
            color: icon,
            alpha,
        };
        let (cx, cy) = (snap(x + w * 0.5), snap(h * 0.5));
        let (left, top) = ((x + w * 0.5 - half).round(), (h * 0.5 - half).round());
        match button {
            WindowButton::Minimize => shapes.push(line([cx - half, cy], [cx + half, cy])),
            WindowButton::Maximize if key.maximized => {
                // Restore: a front window and the corner of the one behind it.
                let back = (2. * scale).round();
                let front = size - back;
                shapes.push(outline(left, top + back, front));
                let (bx, by) = (snap(left + back), snap(top));
                let right = snap(left + size - stroke);
                let bottom = snap(top + front - stroke);
                shapes.push(line([bx, by], [right, by]));
                shapes.push(line([right, by], [right, bottom]));
            }
            WindowButton::Maximize => shapes.push(outline(left, top, size)),
            WindowButton::Close => {
                let reach = half * 0.9;
                shapes.push(line([cx - reach, cy - reach], [cx + reach, cy + reach]));
                shapes.push(line([cx + reach, cy - reach], [cx - reach, cy + reach]));
            }
        }
    }
    shapes
}

#[cfg(test)]
mod tests;
