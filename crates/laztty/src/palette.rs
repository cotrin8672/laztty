use crate::config::{Action, Direction, KeyMap, LaunchCommand};
use laztty_core::{Cell, Cursor, CursorShape, Frame, Rgb};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const COMMANDS: &[(&str, Action)] = &[
    ("New Window", Action::SpawnWindow),
    ("New tab", Action::SpawnTab),
    ("Next tab", Action::ActivateTabRelative(1)),
    ("Previous tab", Action::ActivateTabRelative(-1)),
    ("Split pane left", Action::SplitPane(Direction::Left)),
    ("Split pane right", Action::SplitPane(Direction::Right)),
    ("Split pane up", Action::SplitPane(Direction::Up)),
    ("Split pane down", Action::SplitPane(Direction::Down)),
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
        Action::ActivatePaneDirection(Direction::Up),
    ),
    (
        "Activate pane down",
        Action::ActivatePaneDirection(Direction::Down),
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

impl CommandPalette {
    pub fn new(keys: &KeyMap) -> Self {
        let entries: Vec<_> = COMMANDS
            .iter()
            .map(|(name, action)| Entry {
                name: (*name).to_owned(),
                action: action.clone(),
                shortcut: keys.shortcut(action).unwrap_or_default(),
            })
            .collect();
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
            let (_, _, _, height, first) = self.layout(grid.0, grid.1, self.filtered.len());
            let i = SELECTORS.find(c).filter(|i| *i < height)?;
            return self
                .filtered
                .get(first + i)
                .map(|&idx| self.entries[idx].action.clone());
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
        self.filtered
            .get(self.selected)
            .map(|&idx| self.entries[idx].action.clone())
    }

    fn layout(&self, cols: u16, rows: u16, count: usize) -> (usize, usize, usize, usize, usize) {
        let cols = usize::from(cols);
        let width = if self.is_launcher() {
            cols
        } else {
            cols.min(92)
        };
        let top = usize::from(!self.is_launcher() && rows >= 6);
        let height = count.max(1).min(usize::from(rows).saturating_sub(1 + top));
        let first = self.selected.saturating_sub(height.saturating_sub(1));
        ((cols - width) / 2, top, width, height, first)
    }

    fn command_at(&self, col: u16, row: u16, grid: (u16, u16)) -> Option<Action> {
        let matches = &self.filtered;
        let (left, top, width, height, first) = self.layout(grid.0, grid.1, matches.len());
        let row = usize::from(row);
        if !(left..left + width).contains(&usize::from(col))
            || !(top + 1..=top + height).contains(&row)
        {
            return None;
        }
        matches
            .get(first + row - top - 1)
            .map(|&idx| self.entries[idx].action.clone())
    }

    pub fn press(&mut self, col: u16, row: u16, grid: (u16, u16)) {
        self.pressed = self.command_at(col, row, grid);
    }

    /// The query row and empty results keep the palette open.
    pub fn release(&mut self, col: u16, row: u16, grid: (u16, u16)) -> (bool, Option<Action>) {
        let (left, top, width, height, _) = self.layout(grid.0, grid.1, self.filtered.len());
        let outside = !(left..left + width).contains(&usize::from(col))
            || !(top..=top + height).contains(&usize::from(row));
        let hit = self.command_at(col, row, grid);
        let action = self
            .pressed
            .take()
            .filter(|down| Some(down) == hit.as_ref());
        (outside || action.is_some(), action)
    }

    pub fn draw(&self, frame: &mut Frame) {
        let matches = &self.filtered;
        let (left, top, width, height, first) = self.layout(frame.cols, frame.rows, matches.len());
        let dark = Rgb {
            r: 49,
            g: 49,
            b: 49,
        };
        let light = Rgb {
            r: 214,
            g: 214,
            b: 214,
        };
        let cols = usize::from(frame.cols);
        let launcher = self.is_launcher();
        let dark = if launcher { frame.default_bg } else { dark };
        let light = if launcher { frame.default_fg } else { light };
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
        let prompt = format!("{prefix}{suffix}");
        let blank = Cell {
            text: String::new(),
            fg: light,
            bg: dark,
            default_background: launcher,
            bold: false,
            italic: false,
            underline: None,
            strikeout: false,
            wide: false,
            wide_spacer: false,
        };
        if launcher {
            frame.cells.fill(blank.clone());
        }
        for line in 0..=height {
            let index = first + line.saturating_sub(1);
            let selected = line > 0 && !matches.is_empty() && index == self.selected;
            let (fg, bg) = if selected {
                (dark, light)
            } else {
                (light, dark)
            };
            let start = (top + line) * cols + left;
            if left > 0 && frame.cells[start].wide_spacer {
                frame.cells[start - 1].text.clear();
                frame.cells[start - 1].wide = false;
            }
            let cells = &mut frame.cells[start..start + width];
            if !launcher {
                cells.fill(Cell {
                    fg,
                    bg,
                    ..blank.clone()
                });
            }
            let text = if line == 0 {
                prompt.clone()
            } else if let Some(&idx) = matches.get(index) {
                let entry = &self.entries[idx];
                let label_width = entry.name.width() + entry.shortcut.width() + 3;
                if launcher {
                    if self.mode == Mode::Launcher
                        && let Some(key) = SELECTORS.as_bytes().get(line - 1)
                    {
                        format!(" {}. {}", *key as char, entry.name)
                    } else {
                        format!("    {}", entry.name)
                    }
                } else if !entry.shortcut.is_empty() && label_width <= width {
                    format!(
                        "{}{}{}",
                        entry.name,
                        " ".repeat(width - label_width + 1),
                        entry.shortcut
                    )
                } else {
                    entry.name.to_string()
                }
            } else {
                "No matching commands".into()
            };
            let mut pos = usize::from(!launcher && line > 0);
            for glyph in text.graphemes(true) {
                let w = glyph.width().clamp(1, 2);
                if pos + w > width {
                    break;
                }
                if selected && launcher {
                    for cell in &mut cells[pos..pos + w] {
                        cell.fg = fg;
                        cell.bg = bg;
                        cell.default_background = false;
                    }
                }
                cells[pos].text.push_str(glyph);
                if w == 2 {
                    cells[pos].wide = true;
                    cells[pos + 1].wide_spacer = true;
                }
                pos += w;
            }
        }
        if self.mode == Mode::Launcher {
            frame.input_position = None;
            frame.cursor = None;
            return;
        }
        let col = (left + (prefix.len() + suffix_width).min(width - 1)) as u16;
        let row = top as u16;
        frame.input_position = Some((col, row));
        frame.cursor = Some(Cursor {
            col,
            row,
            blinking: false,
            shape: CursorShape::Beam,
        });
        frame.cursor_bg = light;
        frame.cursor_border = light;
    }
}
