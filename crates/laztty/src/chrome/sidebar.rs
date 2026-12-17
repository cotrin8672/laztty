//! Sidebar tab titles, cell rows, and rounded-pill vector shapes.
use super::layout::{STATUS_DOT_DIP, SidebarLayout, SidebarMetrics, dips};
use crate::{
    cell_row::{Row, blank},
    status_line::{StatusLineOptions, TabLabel, shorten, tab_title},
};
use laztty_render::ChromeShape;
use laztty_terminal_api::{Cell, ProgressState, Rgb};
use std::{collections::HashMap, ops::Range, path::Path};

pub(super) const PILL_RADIUS_DIP: f32 = 8.;
pub(super) const SELECTED_PILL_ALPHA: f32 = 0.10;
const SELECTED_BORDER_ALPHA: f32 = 0.14;
pub(super) const HOVER_PILL_ALPHA: f32 = 0.05;
const HOVER_BORDER_ALPHA: f32 = 0.06;
pub(super) const STATUS_OK: Rgb = Rgb {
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

#[derive(PartialEq)]
pub(super) struct SidebarKey {
    pub(super) tabs: Vec<TabLabel>,
    pub(super) metrics: SidebarMetrics,
    pub(super) cell: (u32, u32),
    pub(super) options: StatusLineOptions,
    pub(super) foreground: Rgb,
    pub(super) hovered_tab: Option<usize>,
}

/// The sidebar title: SSH host and program status when present, else the
/// launch program and directory. Per-tab terminal titles are not part of the
/// session labels, so titles that would display identically within `limit`
/// columns take the tab number, shortening the base title to leave room for it.
pub(super) fn sidebar_titles(
    tabs: &[TabLabel],
    options: StatusLineOptions,
    limit: usize,
) -> Vec<String> {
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
    #[expect(
        clippy::cast_sign_loss,
        reason = "mixed channels are clamped to 0..=255"
    )]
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
pub(super) fn sidebar_cells(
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
pub(super) fn sidebar_shapes(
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
