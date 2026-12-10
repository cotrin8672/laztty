use crate::cell_row::{Row, blank};
use laztty_core::{Cell, Frame, ProgressState, Rgb, TerminalProgress, TerminalSession};
use serde::{Deserialize, Deserializer, de};
use std::{borrow::Cow, num::NonZeroU16, path::Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StatusLineOptions {
    #[serde(deserialize_with = "deserialize_color")]
    pub background: Rgb,
    #[serde(deserialize_with = "deserialize_color")]
    pub surface: Rgb,
    #[serde(deserialize_with = "deserialize_color")]
    pub accent: Rgb,
    pub tab_max_width: NonZeroU16,
    pub directory_max_width: NonZeroU16,
}

impl Default for StatusLineOptions {
    fn default() -> Self {
        Self {
            background: Rgb {
                r: 24,
                g: 24,
                b: 37,
            },
            surface: Rgb {
                r: 49,
                g: 50,
                b: 68,
            },
            accent: Rgb {
                r: 137,
                g: 180,
                b: 250,
            },
            tab_max_width: NonZeroU16::new(24).unwrap(),
            directory_max_width: NonZeroU16::new(10).unwrap(),
        }
    }
}

fn deserialize_color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Rgb, D::Error> {
    crate::config::parse_rgb(&String::deserialize(deserializer)?).map_err(de::Error::custom)
}

/// Footer contents. Tabs live in the sidebar; the footer reads out the active view.
#[derive(PartialEq, Eq)]
struct Labels {
    cols: u16,
    mode: &'static str,
    directory: String,
    program: String,
    progress: Option<TerminalProgress>,
    program_status: Option<String>,
    ssh_host: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TabLabel {
    pub index: usize,
    pub active: bool,
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    pub progress: Option<TerminalProgress>,
    pub ssh_host: Option<String>,
}

#[derive(Default)]
pub struct WindowTitle {
    pane_title: String,
    program_status: Option<String>,
    ssh_host: Option<String>,
}

impl WindowTitle {
    pub fn update(
        &mut self,
        pane_title: &str,
        program_status: Option<&str>,
        ssh_host: Option<&str>,
    ) -> Option<String> {
        if self.pane_title == pane_title
            && self.program_status.as_deref() == program_status
            && self.ssh_host.as_deref() == ssh_host
        {
            return None;
        }
        pane_title.clone_into(&mut self.pane_title);
        self.program_status = program_status.map(str::to_owned);
        self.ssh_host = ssh_host.map(str::to_owned);
        let parts = [
            program_status,
            ssh_host,
            (!pane_title.is_empty()).then_some(pane_title),
            Some("laztty"),
        ];
        Some(parts.into_iter().flatten().collect::<Vec<_>>().join(" — "))
    }
}

pub struct StatusLine {
    options: StatusLineOptions,
    launch_directory: String,
    launch_program: String,
    program: String,
    alternate_screen: Option<bool>,
    labels: Option<Labels>,
}

impl StatusLine {
    pub fn new(program: &str, cwd: &Path, options: StatusLineOptions) -> Self {
        Self {
            options,
            launch_directory: cwd.to_string_lossy().into_owned(),
            program: String::new(),
            launch_program: Path::new(program)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase(),
            alternate_screen: None,
            labels: None,
        }
    }

    pub fn set_options(&mut self, options: StatusLineOptions) {
        if self.options != options {
            self.options = options;
            self.labels = None;
        }
    }

    pub fn update(
        &mut self,
        cells: &mut Vec<Cell>,
        session: &TerminalSession,
        frame: &Frame,
        mode: &'static str,
        cols: u16,
        tabs: &[TabLabel],
    ) {
        let alternate = frame.modes.alternate_screen;
        if self.alternate_screen != Some(alternate) {
            self.alternate_screen = Some(alternate);
            self.program = if alternate {
                session
                    .running_program(&["nvim.exe", "claude.exe"])
                    .unwrap_or_default()
            } else {
                String::new()
            };
        }
        self.update_snapshot(cells, frame, mode, cols, tabs);
    }

    pub(crate) fn update_snapshot(
        &mut self,
        cells: &mut Vec<Cell>,
        frame: &Frame,
        mode: &'static str,
        cols: u16,
        tabs: &[TabLabel],
    ) {
        let program = if self.program.is_empty() {
            &self.launch_program
        } else {
            self.program.trim_end_matches(".exe")
        };
        let name = frame
            .directory
            .as_deref()
            .unwrap_or(&self.launch_directory)
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        let active = tabs.iter().find(|tab| tab.active);
        let labels = Labels {
            cols,
            mode,
            directory: if name.is_empty() {
                "/".into()
            } else {
                shorten(name, usize::from(self.options.directory_max_width.get()))
            },
            program: program.to_ascii_lowercase(),
            progress: frame.progress,
            program_status: active.and_then(|tab| tab.program_status.clone()),
            ssh_host: active.and_then(|tab| tab.ssh_host.clone()),
        };
        self.update_labels(cells, labels);
    }

    fn update_labels(&mut self, cells: &mut Vec<Cell>, labels: Labels) {
        if cells.is_empty() || self.labels.as_ref() != Some(&labels) {
            *cells = labels.cells(self.options);
            self.labels = Some(labels);
        }
    }
}

/// The label a tab shows: its SSH host and program status, else its directory.
pub(crate) fn tab_title(tab: &TabLabel) -> Cow<'_, str> {
    title_text(
        tab.ssh_host.as_deref(),
        tab.program_status.as_deref(),
        &tab.directory,
    )
}

fn title_text<'a>(
    ssh_host: Option<&'a str>,
    program_status: Option<&'a str>,
    directory: &'a str,
) -> Cow<'a, str> {
    match (ssh_host, program_status) {
        (Some(host), Some(status)) => Cow::Owned(format!("{host} · {status}")),
        (Some(host), None) => Cow::Borrowed(host),
        (None, Some(status)) => Cow::Borrowed(status),
        (None, None) => Cow::Borrowed(
            directory
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(""),
        ),
    }
}

pub(crate) fn shorten(s: &str, limit: usize) -> String {
    if s.width() <= limit {
        return s.to_owned();
    }
    let mut result = String::new();
    let mut width = 0;
    for glyph in s.graphemes(true) {
        width += glyph.width().max(1);
        if width >= limit {
            break;
        }
        result.push_str(glyph);
    }
    result.push('…');
    result
}

fn push_progress(label: &mut Row, progress: TerminalProgress, accent: Rgb, background: Rgb) {
    let (prefix, indicator, foreground) = match progress.state {
        ProgressState::Normal | ProgressState::Indeterminate => ("", "…", accent),
        ProgressState::Error => (
            "!",
            "!",
            Rgb {
                r: 240,
                g: 120,
                b: 120,
            },
        ),
        ProgressState::Paused => (
            "Ⅱ",
            "Ⅱ",
            Rgb {
                r: 245,
                g: 215,
                b: 138,
            },
        ),
    };
    let percent = progress
        .percent
        .filter(|_| progress.state != ProgressState::Indeterminate)
        .map(|percent| format!("{prefix}{percent}%"));
    let available = label.cells.len() - label.pos;
    let text = percent
        .as_deref()
        .filter(|text| text.width() < available)
        .unwrap_or(indicator);
    label.push(text, foreground, background, true);
    label.push(" ", foreground, background, false);
}

impl Labels {
    fn cells(&self, options: StatusLineOptions) -> Vec<Cell> {
        let base = options.background;
        let surface = options.surface;
        let accent = options.accent;
        let blank = blank(accent, base, false);
        let cols = usize::from(self.cols);
        if cols == 0 {
            return Vec::new();
        }
        let mut row = Row {
            cells: vec![blank; cols],
            pos: 0,
        };
        let mode_accent = if self.mode == "SEARCH" {
            Rgb {
                r: 166,
                g: 227,
                b: 161,
            }
        } else {
            accent
        };
        row.push(&format!(" {} ", self.mode), base, mode_accent, true);
        row.push("", mode_accent, surface, false);
        if cols >= 46 {
            row.push(" ", accent, surface, false);
            row.glyph("", 2, accent, surface, false);
            row.push("default ", accent, surface, false);
            row.push("", surface, base, false);
            row.push(" ", accent, base, false);
            row.push("", surface, base, false);
        }
        let icon = |program: &str| match program.trim_end_matches(".exe") {
            "nvim" => (
                "",
                Rgb {
                    r: 158,
                    g: 206,
                    b: 106,
                },
            ),
            "claude" => (
                "󰧑",
                Rgb {
                    r: 224,
                    g: 175,
                    b: 104,
                },
            ),
            _ => ("", accent),
        };
        // The active view's readout. It is status, not a control: the whole
        // footer drags the window.
        let width = cols
            .saturating_sub(row.pos + 10)
            .min(usize::from(options.tab_max_width.get()));
        if width > 1 {
            let start = row.pos;
            let mut blank = row.cells[0].clone();
            blank.bg = surface;
            let mut label = Row {
                cells: vec![blank.clone(); width - 1],
                pos: 0,
            };
            let (foreground, background) = (accent, surface);
            label.push(" ", foreground, background, false);
            if let Some(progress) = self.progress {
                push_progress(&mut label, progress, foreground, background);
            }
            if self.program_status.is_none() {
                let (glyph, color) = icon(&self.program);
                label.glyph(glyph, 2, color, background, false);
            }
            let text = title_text(
                self.ssh_host.as_deref(),
                self.program_status.as_deref(),
                &self.directory,
            );
            let limit = width.saturating_sub(label.pos + 2);
            label.push(
                &format!(" {} ", shorten(&text, limit)),
                foreground,
                background,
                self.program_status.is_some(),
            );
            label.cells.truncate((label.pos + 1).min(label.cells.len()));
            blank.text = "".into();
            blank.fg = background;
            blank.bg = base;
            label.cells.push(blank);
            let width = label.cells.len();
            row.cells[start..start + width].clone_from_slice(&label.cells);
            row.pos += width;
        }
        if cols >= row.pos + 10 {
            row.pos = cols - 10;
            row.push("", accent, base, false);
            row.push(" ", base, accent, true);
            row.glyph("󰍹", 2, base, accent, true);
            row.push("local ", base, accent, true);
        }
        row.cells
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_title_reacts_to_pane_status_without_a_title_change() {
        let mut title = WindowTitle::default();
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title.update("shell", Some("Working 42%"), None).as_deref(),
            Some("Working 42% — shell — laztty"),
        );
        assert_eq!(title.update("shell", Some("Working 42%"), None), None);
        assert_eq!(
            title.update("shell", Some("Blocked"), None).as_deref(),
            Some("Blocked — shell — laztty"),
        );
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title
                .update("shell", Some("Blocked"), Some("lab"))
                .as_deref(),
            Some("Blocked — lab — shell — laztty"),
        );
        assert_eq!(title.update("", None, None).as_deref(), Some("laztty"));
    }

    fn labels(cols: u16) -> Labels {
        Labels {
            cols,
            mode: "NORMAL",
            directory: "active-dir".into(),
            program: "nu".into(),
            progress: None,
            program_status: None,
            ssh_host: None,
        }
    }

    fn row_text(cells: &[Cell]) -> String {
        cells.iter().map(|cell| cell.text.as_str()).collect()
    }

    #[test]
    fn footer_reads_out_the_active_views_status_host_and_directory() {
        let options = StatusLineOptions::default();
        let mut labels = labels(100);
        assert!(row_text(&labels.cells(options)).contains("active-dir"));
        labels.program_status = Some("Working 42%".into());
        assert!(row_text(&labels.cells(options)).contains("Working 42%"));
        labels.ssh_host = Some("lab".into());
        labels.program_status = Some("Busy".into());
        assert!(row_text(&labels.cells(options)).contains("lab · Busy"));
        labels.program_status = None;
        let text = row_text(&labels.cells(options));
        assert!(text.contains("lab") && !text.contains("active-dir"));
    }

    #[test]
    fn footer_takes_the_active_tabs_status_and_the_frames_progress() {
        let tabs: Vec<_> = (0..2)
            .map(|index| TabLabel {
                index,
                active: index == 0,
                directory: "dir".into(),
                program: "nu".into(),
                program_status: Some(format!("job{index}")),
                progress: Some(TerminalProgress {
                    state: ProgressState::Paused,
                    percent: Some(17),
                }),
                ssh_host: None,
            })
            .collect();
        let mut frame = crate::host::compose::tests::frame(100, 2, "");
        frame.progress = Some(TerminalProgress {
            state: ProgressState::Normal,
            percent: Some(42),
        });
        let mut line = StatusLine::new("nu", Path::new("."), StatusLineOptions::default());
        let mut cells = Vec::new();
        line.update_snapshot(&mut cells, &frame, "NORMAL", 100, &tabs);
        let text = row_text(&cells);
        assert!(text.contains("42%  job0"));
        assert!(
            !text.contains("job1"),
            "other tabs are listed in the sidebar"
        );

        frame.progress = None;
        line.update_snapshot(&mut cells, &frame, "NORMAL", 100, &tabs);
        let text = row_text(&cells);
        assert!(text.contains("job0") && !text.contains('%'));
    }

    #[test]
    fn footer_fills_its_width_and_closes_the_readout_with_a_narrow_cap() {
        let options = StatusLineOptions::default();
        for cols in [1, 12, 55, 100] {
            assert_eq!(labels(cols).cells(options).len(), usize::from(cols));
        }
        let cells = labels(100).cells(options);
        let readout_end = cells
            .iter()
            .rposition(|cell| cell.bg == options.surface)
            .unwrap();
        {
            let last = &cells[readout_end + 1];
            assert_eq!(last.text, "");
            assert!(!last.wide_spacer && !last.wide);
            assert_eq!((last.fg, last.bg), (options.surface, options.background));
        }
    }

    #[test]
    fn changing_options_refreshes_cached_colors_and_readout_width() {
        let status = || Labels {
            program_status: Some("a status long enough to fill the readout".into()),
            ..labels(100)
        };
        let surface_cells =
            |cells: &[Cell], surface| cells.iter().filter(|cell| cell.bg == surface).count();
        let defaults = StatusLineOptions::default();
        let mut line = StatusLine::new("nu", Path::new("."), defaults);
        let mut cells = Vec::new();
        line.update_labels(&mut cells, status());
        let wide = surface_cells(&cells, defaults.surface);

        let options = StatusLineOptions {
            background: Rgb { r: 1, g: 2, b: 3 },
            surface: Rgb { r: 4, g: 5, b: 6 },
            accent: Rgb { r: 7, g: 8, b: 9 },
            tab_max_width: NonZeroU16::new(12).unwrap(),
            ..defaults
        };
        line.set_options(options);
        line.update_labels(&mut cells, status());
        assert_eq!(surface_cells(&cells, options.surface), wide - 12);
        assert_eq!(
            (cells[0].fg, cells[0].bg),
            (options.background, options.accent)
        );
        assert_eq!(cells[99].bg, options.accent, "right-hand readout");
    }
}
