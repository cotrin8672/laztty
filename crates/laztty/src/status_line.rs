use laztty_core::{Cell, Frame, Rgb, TerminalSession};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const BASE: Rgb = Rgb {
    r: 24,
    g: 24,
    b: 37,
};
const SURFACE: Rgb = Rgb {
    r: 49,
    g: 50,
    b: 68,
};
const BLUE: Rgb = Rgb {
    r: 137,
    g: 180,
    b: 250,
};

#[derive(PartialEq, Eq)]
struct Labels {
    cols: u16,
    mode: &'static str,
    directory: String,
    program: String,
}

pub struct StatusLine {
    last_directory: String,
    launch_program: String,
    program: String,
    alternate_screen: Option<bool>,
    labels: Option<Labels>,
}

impl StatusLine {
    pub fn new(program: &str) -> Self {
        Self {
            last_directory: std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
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

    pub fn update(
        &mut self,
        cells: &mut Vec<Cell>,
        session: &TerminalSession,
        frame: &Frame,
        mode: &'static str,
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
        let program = if self.program.is_empty() {
            &self.launch_program
        } else {
            self.program.trim_end_matches(".exe")
        };
        // With no directory report, keep the last path-like Nushell title
        // when a foreground application sets an unrelated window title.
        if frame.directory.is_none()
            && frame.title != self.last_directory
            && (frame.title == "~"
                || frame.title.starts_with("~\\")
                || frame.title.starts_with("~/")
                || Path::new(&frame.title).is_absolute())
        {
            self.last_directory.clone_from(&frame.title);
        }
        let dir = frame.directory.as_deref().unwrap_or(&self.last_directory);
        let name = dir
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        let labels = Labels {
            cols: frame.cols,
            mode,
            directory: if name.is_empty() {
                "/".into()
            } else {
                shorten(name, 10)
            },
            program: program.to_ascii_lowercase(),
        };
        if cells.is_empty() || self.labels.as_ref() != Some(&labels) {
            *cells = labels.cells();
            self.labels = Some(labels);
        }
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

struct Row {
    cells: Vec<Cell>,
    pos: usize,
}

impl Row {
    fn push(&mut self, text: &str, fg: Rgb, bg: Rgb, bold: bool) {
        for glyph in text.graphemes(true) {
            let width = glyph.width().clamp(1, 2);
            if !self.glyph(glyph, width, fg, bg, bold) {
                break;
            }
        }
    }

    fn glyph(&mut self, glyph: &str, width: usize, fg: Rgb, bg: Rgb, bold: bool) -> bool {
        if self.pos + width > self.cells.len() {
            return false;
        }
        let cell = &mut self.cells[self.pos];
        cell.text = glyph.to_string();
        cell.fg = fg;
        cell.bg = bg;
        cell.bold = bold;
        cell.wide = width == 2;
        if width == 2 {
            self.cells[self.pos + 1].wide_spacer = true;
            self.cells[self.pos + 1].bg = bg;
        }
        self.pos += width;
        true
    }
}

impl Labels {
    fn cells(&self) -> Vec<Cell> {
        let blank = Cell {
            text: String::new(),
            fg: BLUE,
            bg: BASE,
            default_background: false,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            wide: false,
            wide_spacer: false,
        };
        let cols = usize::from(self.cols);
        let mut row = Row {
            cells: vec![blank; cols],
            pos: 0,
        };
        let accent = if self.mode == "SEARCH" {
            Rgb {
                r: 166,
                g: 227,
                b: 161,
            }
        } else {
            BLUE
        };
        row.push(&format!(" {} ", self.mode), BASE, accent, true);
        row.push("", accent, SURFACE, false);
        if cols >= 46 {
            row.push(" ", BLUE, SURFACE, false);
            row.glyph("", 2, BLUE, SURFACE, false);
            row.push("default ", BLUE, SURFACE, false);
            row.push("", SURFACE, BASE, false);
            row.push(" ", BLUE, BASE, false);
            row.push("", SURFACE, BASE, false);
        }
        row.push(" 1  ", BLUE, SURFACE, false);
        let (icon, color) = match self.program.as_str() {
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
            _ => ("", BLUE),
        };
        row.glyph(icon, 2, color, SURFACE, false);
        row.push(&format!(" {} ", self.directory), BLUE, SURFACE, false);
        row.push("", SURFACE, BASE, false);
        if cols >= row.pos + 10 {
            row.pos = cols - 10;
            row.push("", BLUE, BASE, false);
            row.push(" ", BASE, BLUE, true);
            row.glyph("󰍹", 2, BASE, BLUE, true);
            row.push("local ", BASE, BLUE, true);
        }
        row.cells
    }
}
