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

#[derive(PartialEq, Eq)]
struct Labels {
    cols: u16,
    mode: &'static str,
    directory: String,
    program: String,
    progress: Option<TerminalProgress>,
    tabs: Vec<TabLabel>,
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
    tab_ranges: Vec<(std::ops::Range<u16>, usize)>,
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
            tab_ranges: Vec::new(),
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
            tabs: tabs.to_vec(),
        };
        self.update_labels(cells, labels);
    }

    fn update_labels(&mut self, cells: &mut Vec<Cell>, labels: Labels) {
        if cells.is_empty() || self.labels.as_ref() != Some(&labels) {
            let (row, ranges) = labels.cells(self.options);
            *cells = row;
            self.tab_ranges = ranges;
            self.labels = Some(labels);
        }
    }

    pub fn tab_at(&self, col: u16) -> Option<usize> {
        self.tab_ranges
            .iter()
            .find_map(|(range, index)| range.contains(&col).then_some(*index))
    }
}

fn shorten(s: &str, limit: usize) -> String {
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
    fn cells(&self, options: StatusLineOptions) -> (Vec<Cell>, Vec<(std::ops::Range<u16>, usize)>) {
        let base = options.background;
        let surface = options.surface;
        let accent = options.accent;
        let blank = blank(accent, base, false);
        let cols = usize::from(self.cols);
        if cols == 0 {
            return (Vec::new(), Vec::new());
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
        let mut tabs = self.tabs.clone();
        if tabs.is_empty() {
            tabs.push(TabLabel {
                index: 0,
                active: true,
                directory: self.directory.clone(),
                program: self.program.clone(),
                program_status: None,
                progress: self.progress,
                ssh_host: None,
            });
        }
        for tab in tabs.iter_mut().filter(|tab| tab.active) {
            tab.directory.clone_from(&self.directory);
            tab.program.clone_from(&self.program);
            tab.progress = self.progress;
        }
        let available = cols.saturating_sub(row.pos + 10);
        let count = (available / 6).max(1).min(tabs.len());
        let active = tabs.iter().position(|tab| tab.active).unwrap_or(0);
        let first = active.saturating_sub(count - 1).min(tabs.len() - count);
        let mut ranges = Vec::new();
        for tab in &tabs[first..first + count] {
            let width = (available / count).min(usize::from(options.tab_max_width.get()));
            if width == 0 {
                break;
            }
            let start = row.pos;
            let mut blank = row.cells[0].clone();
            blank.bg = if tab.active { surface } else { base };
            let mut label = Row {
                cells: vec![blank.clone(); width - 1],
                pos: 0,
            };
            let foreground = if tab.active { accent } else { accent * 0.75 };
            let background = blank.bg;
            label.push(
                &format!(" {} ", tab.index + 1),
                foreground,
                background,
                tab.active,
            );
            if let Some(progress) = tab.progress {
                push_progress(&mut label, progress, foreground, background);
            }
            if tab.program_status.is_none() {
                let (glyph, color) = icon(&tab.program);
                label.glyph(glyph, 2, color, background, false);
            }
            let text = match (tab.ssh_host.as_deref(), tab.program_status.as_deref()) {
                (Some(host), Some(status)) => Cow::Owned(format!("{host} · {status}")),
                (Some(host), None) => Cow::Borrowed(host),
                (None, Some(status)) => Cow::Borrowed(status),
                (None, None) => Cow::Borrowed(
                    tab.directory
                        .trim_end_matches(['/', '\\'])
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(""),
                ),
            };
            let limit = width.saturating_sub(label.pos + 2);
            label.push(
                &format!(" {} ", shorten(&text, limit)),
                foreground,
                background,
                tab.program_status.is_some(),
            );
            if tabs.len() == 1 {
                label.cells.truncate((label.pos + 1).min(label.cells.len()));
            }
            blank.text = "".into();
            blank.fg = background;
            blank.bg = base;
            label.cells.push(blank);
            let width = label.cells.len();
            row.cells[start..start + width].clone_from_slice(&label.cells);
            row.pos += width;
            if tabs.len() > 1 {
                ranges.push((start as u16..row.pos as u16, tab.index));
            }
        }
        if cols >= row.pos + 10 {
            row.pos = cols - 10;
            row.push("", accent, base, false);
            row.push(" ", base, accent, true);
            row.glyph("󰍹", 2, base, accent, true);
            row.push("local ", base, accent, true);
        }
        (row.cells, ranges)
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

    #[test]
    fn footer_shows_each_tabs_status_inside_its_own_hit_range() {
        let mut labels = Labels {
            cols: 100,
            mode: "NORMAL",
            directory: "active-dir".into(),
            program: "nu".into(),
            progress: None,
            tabs: ["Working 42%", "Blocked (auth)"]
                .into_iter()
                .enumerate()
                .map(|(index, status)| TabLabel {
                    index,
                    active: index == 0,
                    directory: format!("project-{index}"),
                    program: "nu".into(),
                    program_status: Some(status.into()),
                    progress: None,
                    ssh_host: None,
                })
                .collect(),
        };
        let text = |cells: &[Cell], range: &std::ops::Range<u16>| {
            cells[usize::from(range.start)..usize::from(range.end)]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
        };
        let options = StatusLineOptions::default();
        let (cells, ranges) = labels.cells(options);
        assert!(text(&cells, &ranges[0].0).contains("Working 42%"));
        assert!(text(&cells, &ranges[1].0).contains("Blocked (auth)"));
        assert!(!text(&cells, &ranges[0].0).contains("Blocked"));
        labels.tabs[1].program_status = None;
        let (cells, updated_ranges) = labels.cells(options);
        assert_eq!(ranges, updated_ranges);
        assert!(text(&cells, &ranges[1].0).contains("project-1"));
        assert!(text(&cells, &ranges[0].0).contains("Working 42%"));
        labels.tabs[0].ssh_host = Some("lab".into());
        labels.tabs[0].program_status = Some("Busy".into());
        let (cells, updated_ranges) = labels.cells(options);
        assert_eq!(ranges, updated_ranges);
        assert!(text(&cells, &ranges[0].0).contains("lab · Busy"));
        labels.tabs[0].program_status = None;
        let (cells, _) = labels.cells(options);
        assert!(text(&cells, &ranges[0].0).contains("lab"));
    }

    #[test]
    fn footer_progress_refreshes_and_clears_inside_each_tab_range() {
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
        let ranges = line.tab_ranges.clone();
        let text = |cells: &[Cell], tab: usize| {
            let (range, _) = &ranges[tab];
            cells[usize::from(range.start)..usize::from(range.end)]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
        };
        assert!(text(&cells, 0).contains("42%  job0"));
        assert!(text(&cells, 1).contains("Ⅱ17%  job1"));

        frame.progress = None;
        line.update_snapshot(&mut cells, &frame, "NORMAL", 100, &tabs);
        assert_eq!(line.tab_ranges, ranges);
        assert!(text(&cells, 0).contains("job0"));
        assert!(!text(&cells, 0).contains('%'));
        assert!(text(&cells, 1).contains("Ⅱ17%  job1"));
    }

    #[test]
    fn footer_keeps_the_active_tab_visible_and_hit_ranges_exclude_readouts() {
        let mut labels = Labels {
            cols: 55,
            mode: "NORMAL",
            directory: "active".into(),
            program: "nu".into(),
            progress: None,
            tabs: (0..10)
                .map(|index| TabLabel {
                    index,
                    active: index == 9,
                    directory: format!("project-{index}"),
                    program: "nu".into(),
                    program_status: None,
                    progress: None,
                    ssh_host: None,
                })
                .collect(),
        };
        let options = StatusLineOptions::default();
        let (cells, ranges) = labels.cells(options);
        assert_eq!(cells.len(), 55);
        assert_eq!(ranges.last().map(|(_, index)| *index), Some(9));
        let mut line = StatusLine::new("nu", Path::new("."), options);
        line.tab_ranges = ranges;
        assert_eq!(line.tab_at(0), None);
        assert_eq!(line.tab_at(54), None);
        for (range, index) in &line.tab_ranges {
            assert_eq!(line.tab_at(range.start), Some(*index));
            assert_eq!(line.tab_at(range.end - 1), Some(*index));
            let last = &cells[usize::from(range.end - 1)];
            assert_eq!(last.text, "");
            assert!(!last.wide_spacer && !last.wide);
        }
        labels.tabs.retain(|tab| tab.active);
        assert!(
            labels.cells(options).1.is_empty(),
            "the whole single-tab footer can drag the window"
        );
    }

    #[test]
    fn changing_options_refreshes_cached_colors_and_hit_ranges() {
        let labels = || Labels {
            cols: 100,
            mode: "NORMAL",
            directory: "active".into(),
            program: "nu".into(),
            progress: None,
            tabs: (0..2)
                .map(|index| TabLabel {
                    index,
                    active: index == 0,
                    directory: format!("project-{index}"),
                    program: "nu".into(),
                    program_status: None,
                    progress: None,
                    ssh_host: None,
                })
                .collect(),
        };
        let defaults = StatusLineOptions::default();
        let mut line = StatusLine::new("nu", Path::new("."), defaults);
        let mut cells = Vec::new();
        line.update_labels(&mut cells, labels());
        assert_eq!(line.tab_ranges[0].0.len(), 24);

        let options = StatusLineOptions {
            background: Rgb { r: 1, g: 2, b: 3 },
            surface: Rgb { r: 4, g: 5, b: 6 },
            accent: Rgb { r: 7, g: 8, b: 9 },
            tab_max_width: NonZeroU16::new(12).unwrap(),
            ..defaults
        };
        line.set_options(options);
        line.update_labels(&mut cells, labels());
        let (active, _) = &line.tab_ranges[0];
        assert_eq!(active.len(), 12);
        let cell = &cells[usize::from(active.start)];
        assert_eq!((cell.fg, cell.bg), (options.accent, options.surface));
        assert_eq!(line.tab_at(active.end), Some(1));
        let outside_tabs = line.tab_ranges[1].0.end;
        assert_eq!(line.tab_at(outside_tabs), None);
        assert_eq!(cells[usize::from(outside_tabs)].bg, options.background);
    }
}
