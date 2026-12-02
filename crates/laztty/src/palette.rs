use crate::config::{Action, KeyMap};
use laztty_core::{Cell, Cursor, CursorShape, Frame, Rgb};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const COMMANDS: &[(&str, Action)] = &[
    ("Copy selection to clipboard", Action::CopyTo),
    ("Paste from clipboard", Action::PasteFrom),
    ("Scroll up one page", Action::ScrollByPage(-1)),
    ("Scroll down one page", Action::ScrollByPage(1)),
    ("Search scrollback", Action::Search),
    ("Increase font size", Action::IncreaseFontSize),
    ("Decrease font size", Action::DecreaseFontSize),
    ("Reset font size", Action::ResetFontSize),
    ("Toggle Acrylic background blur", Action::ToggleBackdrop),
    ("Toggle full screen", Action::ToggleFullScreen),
    ("Toggle maximized window", Action::ToggleMaximizeWindow),
    ("Minimize window", Action::MinimizeWindow),
    ("Reload configuration", Action::ReloadConfiguration),
    ("Close current pane", Action::CloseCurrentPane(true)),
];

pub struct CommandPalette {
    entries: Vec<Entry>,
    query: String,
    selected: usize,
    pressed: Option<Action>,
}

struct Entry {
    name: &'static str,
    action: Action,
    shortcut: String,
}

impl CommandPalette {
    pub fn new(keys: &KeyMap) -> Self {
        let entries = COMMANDS
            .iter()
            .map(|(name, action)| Entry {
                name,
                action: action.clone(),
                shortcut: keys.shortcut(action).unwrap_or_default(),
            })
            .collect();
        Self {
            entries,
            query: String::new(),
            selected: 0,
            pressed: None,
        }
    }

    fn matches(&self) -> Vec<&Entry> {
        let query = self.query.to_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                let name = entry.name.to_ascii_lowercase();
                query.split_whitespace().all(|word| name.contains(word))
            })
            .collect()
    }

    pub fn type_text(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.selected = 0;
    }

    pub fn backspace(&mut self) {
        if let Some((offset, _)) = self.query.grapheme_indices(true).next_back() {
            self.query.truncate(offset);
        }
        self.selected = 0;
    }

    pub fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.matches().len().saturating_sub(1));
    }

    pub fn action(&self) -> Option<Action> {
        self.matches()
            .get(self.selected)
            .map(|entry| entry.action.clone())
    }

    fn layout(&self, cols: u16, rows: u16, count: usize) -> (usize, usize, usize, usize, usize) {
        let cols = usize::from(cols);
        let width = cols.min(92);
        let top = usize::from(rows >= 6);
        let height = count.max(1).min(usize::from(rows).saturating_sub(1 + top));
        let first = self.selected.saturating_sub(height.saturating_sub(1));
        ((cols - width) / 2, top, width, height, first)
    }

    fn command_at(&self, col: u16, row: u16, grid: (u16, u16)) -> Option<Action> {
        let matches = self.matches();
        let (left, top, width, height, first) = self.layout(grid.0, grid.1, matches.len());
        let row = usize::from(row);
        if !(left..left + width).contains(&usize::from(col))
            || !(top + 1..=top + height).contains(&row)
        {
            return None;
        }
        matches
            .get(first + row - top - 1)
            .map(|entry| entry.action.clone())
    }

    pub fn press(&mut self, col: u16, row: u16, grid: (u16, u16)) {
        self.pressed = self.command_at(col, row, grid);
    }

    /// The query row and empty results keep the palette open.
    pub fn release(&mut self, col: u16, row: u16, grid: (u16, u16)) -> (bool, Option<Action>) {
        let (left, top, width, height, _) = self.layout(grid.0, grid.1, self.matches().len());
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
        let matches = self.matches();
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
        let available = width.saturating_sub(3);
        let mut suffix = self.query.as_str();
        let mut suffix_width = suffix.width();
        for glyph in self.query.graphemes(true) {
            if suffix_width <= available {
                break;
            }
            suffix = &suffix[glyph.len()..];
            suffix_width = suffix_width.saturating_sub(glyph.width());
        }
        let prompt = format!("> {suffix}");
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
            cells.fill(Cell {
                text: String::new(),
                fg,
                bg,
                default_background: false,
                bold: false,
                italic: false,
                underline: false,
                strikeout: false,
                wide: false,
                wide_spacer: false,
            });
            let text = if line == 0 {
                prompt.clone()
            } else if let Some(entry) = matches.get(index) {
                let label_width = entry.name.width() + entry.shortcut.width() + 3;
                if !entry.shortcut.is_empty() && label_width <= width {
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
            let mut pos = usize::from(line > 0);
            for glyph in text.graphemes(true) {
                let w = glyph.width().clamp(1, 2);
                if pos + w > width {
                    break;
                }
                cells[pos].text.push_str(glyph);
                if w == 2 {
                    cells[pos].wide = true;
                    cells[pos + 1].wide_spacer = true;
                }
                pos += w;
            }
        }
        let col = (left + (2 + suffix_width).min(width - 1)) as u16;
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
