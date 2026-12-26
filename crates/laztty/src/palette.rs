use crate::cell_row::write_text;
use crate::config::{Action, KeyMap, LaunchCommand};
use laztty_session::Direction;
use laztty_terminal_api::{Cell, Cursor, CursorShape, Frame, Rgb, SmolStr};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const COMMANDS: &[(&str, Action)] = &[
    ("New Window", Action::SpawnWindow),
    ("New tab", Action::SpawnTab),
    ("Next tab", Action::ActivateTabRelative(1)),
    ("Previous tab", Action::ActivateTabRelative(-1)),
    ("Split pane left", Action::SplitPane(Direction::Left)),
    ("Split pane right", Action::SplitPane(Direction::Right)),
    ("Split pane up", Action::SplitPane(Direction::Above)),
    ("Split pane down", Action::SplitPane(Direction::Below)),
    (
        "Activate pane left",
        Action::ActivatePaneDirection(Direction::Left),
    ),
    (
        "Activate pane right",
        Action::ActivatePaneDirection(Direction::Right),
    ),
    (
        "Activate pane up",
        Action::ActivatePaneDirection(Direction::Above),
    ),
    (
        "Activate pane down",
        Action::ActivatePaneDirection(Direction::Below),
    ),
    ("Copy selection to clipboard", Action::CopyTo),
    ("Paste from clipboard", Action::PasteFrom),
    ("Previous shell prompt", Action::ScrollByPrompt(-1)),
    ("Next shell prompt", Action::ScrollByPrompt(1)),
    ("Scroll up one page", Action::ScrollByPage(-1)),
    ("Scroll down one page", Action::ScrollByPage(1)),
    ("Search scrollback", Action::Search),
    ("Activate copy mode", Action::ActivateCopyMode),
    ("Clear scrollback", Action::ClearScrollback),
    ("Increase font size", Action::IncreaseFontSize),
    ("Decrease font size", Action::DecreaseFontSize),
    ("Reset font size", Action::ResetFontSize),
    ("Toggle Acrylic background blur", Action::ToggleBackdrop),
    ("Toggle full screen", Action::ToggleFullScreen),
    ("Toggle maximized window", Action::ToggleMaximizeWindow),
    ("Minimize window", Action::MinimizeWindow),
    ("Reload configuration", Action::ReloadConfiguration),
    ("Close current pane", Action::CloseCurrentPane(true)),
    ("Close current tab", Action::CloseCurrentTab(true)),
];

pub struct CommandPalette {
    mode: Mode,
    entries: Vec<Entry>,
    filtered: Vec<usize>,
    query: String,
    selected: usize,
    pressed: Option<Action>,
}

#[derive(PartialEq)]
enum Mode {
    Commands,
    Launcher,
    Filter,
}

const SELECTORS: &str = "1234567890abcdefghijklmnopqrstuvwxyz";

struct Entry {
    name: String,
    action: Action,
    shortcut: String,
}

struct Layout {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    first: usize,
}

impl Layout {
    fn contains(&self, col: u16, row: u16) -> bool {
        (self.left..self.left + self.width).contains(&usize::from(col))
            && (self.top..=self.top + self.height).contains(&usize::from(row))
    }

    fn row<'a>(&self, cells: &'a mut [Cell], cols: usize, line: usize) -> &'a mut [Cell] {
        let start = (self.top + line) * cols + self.left;
        if self.left > 0 && cells[start].wide_spacer {
            cells[start - 1].text = SmolStr::default();
            cells[start - 1].wide = false;
        }
        &mut cells[start..start + self.width]
    }
}

impl CommandPalette {
    pub fn new(keys: &KeyMap) -> Self {
        let mut entries: Vec<_> = COMMANDS
            .iter()
            .map(|(name, action)| Entry {
                name: (*name).to_owned(),
                action: action.clone(),
                shortcut: keys.shortcut(action).unwrap_or_default(),
            })
            .collect();
        entries.extend(keys.descriptions().map(|(name, mode, lhs, action)| Entry {
            name: name.into(),
            shortcut: if mode == "n" {
                lhs.into()
            } else {
                format!("{mode}: {lhs}")
            },
            action: action.clone(),
        }));
        Self {
            mode: Mode::Commands,
            filtered: (0..entries.len()).collect(),
            entries,
            query: String::new(),
            selected: 0,
            pressed: None,
        }
    }

    pub fn launcher(keys: &KeyMap, menu: &[LaunchCommand]) -> Self {
        let mut palette = Self::new(keys);
        palette.mode = Mode::Launcher;
        palette.entries.splice(
            0..0,
            menu.iter().map(|command| Entry {
                name: command
                    .label
                    .clone()
                    .unwrap_or_else(|| command.args.join(" ")),
                action: Action::SpawnCommandInNewWindow(command.clone()),
                shortcut: String::new(),
            }),
        );
        palette.filtered = (0..palette.entries.len()).collect();
        palette.selected = menu.len();
        palette
    }

    pub fn is_launcher(&self) -> bool {
        self.mode != Mode::Commands
    }

    pub fn input_char(&mut self, c: char, grid: (u16, u16)) -> Option<Action> {
        if self.mode == Mode::Launcher {
            if c == '/' {
                self.mode = Mode::Filter;
                return None;
            }
            let layout = self.layout(grid.0, grid.1);
            let row = SELECTORS.find(c).filter(|&i| i < layout.height)?;
            return self
                .entry(layout.first + row)
                .map(|entry| entry.action.clone());
        }
        let mut buf = [0; 4];
        self.type_text(c.encode_utf8(&mut buf));
        None
    }

    fn refilter(&mut self) {
        self.selected = 0;
        self.filtered = if self.query.is_empty() {
            (0..self.entries.len()).collect()
        } else if self.is_launcher() {
            use nucleo_matcher::{
                Matcher, Utf32Str,
                pattern::{CaseMatching, Normalization, Pattern},
            };
            let pattern = Pattern::parse(&self.query, CaseMatching::Smart, Normalization::Smart);
            let mut matcher = Matcher::default();
            let mut buf = Vec::new();
            let mut scores: Vec<_> = self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(i, entry)| {
                    pattern
                        .score(Utf32Str::new(&entry.name, &mut buf), &mut matcher)
                        .map(|score| (std::cmp::Reverse(score), i))
                })
                .collect();
            scores.sort_unstable();
            scores.into_iter().map(|(_, i)| i).collect()
        } else {
            let query = self.query.to_lowercase();
            self.entries
                .iter()
                .enumerate()
                .filter_map(|(i, entry)| {
                    let name = entry.name.to_lowercase();
                    query
                        .split_whitespace()
                        .all(|word| name.contains(word))
                        .then_some(i)
                })
                .collect()
        };
    }

    pub fn type_text(&mut self, text: &str) {
        if self.mode == Mode::Launcher {
            self.mode = Mode::Filter;
        }
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.refilter();
    }

    pub fn backspace(&mut self) {
        if let Some((offset, _)) = self.query.grapheme_indices(true).next_back() {
            self.query.truncate(offset);
        }
        self.refilter();
    }

    pub fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.filtered.len().saturating_sub(1));
    }

    pub fn action(&self) -> Option<Action> {
        self.entry(self.selected).map(|entry| entry.action.clone())
    }

    fn entry(&self, index: usize) -> Option<&Entry> {
        self.filtered.get(index).map(|&idx| &self.entries[idx])
    }

    fn layout(&self, cols: u16, rows: u16) -> Layout {
        let cols = usize::from(cols);
        let launcher = self.is_launcher();
        let width = if launcher { cols } else { cols.min(92) };
        let top = usize::from(!launcher && rows >= 6);
        let height = self
            .filtered
            .len()
            .max(1)
            .min(usize::from(rows).saturating_sub(1 + top));
        Layout {
            left: (cols - width) / 2,
            top,
            width,
            height,
            first: self.selected.saturating_sub(height.saturating_sub(1)),
        }
    }

    fn hit(&self, col: u16, row: u16, grid: (u16, u16)) -> (bool, Option<&Action>) {
        let layout = self.layout(grid.0, grid.1);
        if !layout.contains(col, row) {
            return (false, None);
        }
        let action = usize::from(row)
            .checked_sub(layout.top + 1)
            .and_then(|offset| self.entry(layout.first + offset))
            .map(|entry| &entry.action);
        (true, action)
    }

    pub fn press(&mut self, col: u16, row: u16, grid: (u16, u16)) {
        self.pressed = self.hit(col, row, grid).1.cloned();
    }

    /// The query row and empty results keep the palette open.
    pub fn release(&mut self, col: u16, row: u16, grid: (u16, u16)) -> (bool, Option<Action>) {
        let pressed = self.pressed.take();
        let (inside, hit) = self.hit(col, row, grid);
        let action = pressed.filter(|down| Some(down) == hit);
        (!inside || action.is_some(), action)
    }

    fn entry_label(&self, row: usize, layout: &Layout) -> Cow<'_, str> {
        let Some(entry) = self.entry(layout.first + row) else {
            return "No matching commands".into();
        };
        match self.mode {
            Mode::Launcher if let Some(&key) = SELECTORS.as_bytes().get(row) => {
                format!(" {}. {}", char::from(key), entry.name).into()
            }
            Mode::Launcher | Mode::Filter => format!("    {}", entry.name).into(),
            Mode::Commands => {
                let label_width = entry.name.width() + entry.shortcut.width() + 3;
                if entry.shortcut.is_empty() || label_width > layout.width {
                    return entry.name.as_str().into();
                }
                let spaces = " ".repeat(layout.width - label_width + 1);
                format!("{}{spaces}{}", entry.name, entry.shortcut).into()
            }
        }
    }

    fn prompt(&self, width: usize) -> (String, usize) {
        let prefix = match self.mode {
            Mode::Commands => "> ",
            Mode::Launcher => "Select an item and press Enter=launch  Esc=cancel  /=filter",
            Mode::Filter => "Fuzzy matching: ",
        };
        let available = width.saturating_sub(prefix.len() + 1);
        let mut suffix = self.query.as_str();
        let mut suffix_width = suffix.width();
        for glyph in self.query.graphemes(true) {
            if suffix_width <= available {
                break;
            }
            suffix = &suffix[glyph.len()..];
            suffix_width = suffix_width.saturating_sub(glyph.width());
        }
        (format!("{prefix}{suffix}"), prefix.len() + suffix_width)
    }

    pub fn draw(&self, frame: &mut Frame) {
        if frame.cols == 0 || frame.rows == 0 {
            return;
        }
        let layout = self.layout(frame.cols, frame.rows);
        let cols = usize::from(frame.cols);
        let launcher = self.is_launcher();
        let (fg, bg) = if launcher {
            (frame.default_fg, frame.default_bg)
        } else {
            (
                Rgb {
                    r: 214,
                    g: 214,
                    b: 214,
                },
                Rgb {
                    r: 49,
                    g: 49,
                    b: 49,
                },
            )
        };
        let normal = Cell::blank(fg, bg, launcher);
        let highlight = Cell::blank(bg, fg, false);
        let cells = frame.cells_mut();
        if launcher {
            cells.fill(normal.clone());
        }

        let (prompt, cursor_offset) = self.prompt(layout.width);
        let header = layout.row(cells, cols, 0);
        if !launcher {
            header.fill(normal.clone());
        }
        write_text(header, &prompt, |_| {});

        for row in 0..layout.height {
            let selected = !self.filtered.is_empty() && layout.first + row == self.selected;
            let text = self.entry_label(row, &layout);
            let row = layout.row(cells, cols, row + 1);
            if !launcher {
                row.fill(if selected {
                    highlight.clone()
                } else {
                    normal.clone()
                });
            }
            write_text(&mut row[usize::from(!launcher)..], &text, |span| {
                if selected && launcher {
                    for cell in span {
                        cell.fg = highlight.fg;
                        cell.bg = highlight.bg;
                        cell.default_background = false;
                    }
                }
            });
        }

        frame.extra_cursors.clear();
        if self.mode == Mode::Launcher {
            frame.input_position = None;
            frame.cursor = None;
            return;
        }
        let col = (layout.left + cursor_offset.min(layout.width - 1)) as u16;
        let row = layout.top as u16;
        frame.input_position = Some((col, row));
        frame.cursor = Some(Cursor {
            col,
            row,
            blinking: false,
            shape: CursorShape::Beam,
        });
        frame.cursor_bg = fg;
        frame.cursor_border = fg;
    }
}

#[cfg(test)]
mod tests;
