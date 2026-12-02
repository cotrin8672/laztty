use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{TermMode, cell::Flags, color::Colors};
pub use alacritty_terminal::vte::ansi::Rgb;
use alacritty_terminal::vte::ansi::{Color, CursorShape as VtShape, NamedColor};

use super::Screen;

#[derive(Clone, Debug)]
pub struct Frame {
    pub selection: Vec<std::ops::RangeInclusive<usize>>,
    pub cursor_fg: Rgb,
    pub cursor_bg: Rgb,
    pub cursor_border: Rgb,
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    pub cursor: Option<Cursor>,
    /// Visible insertion position, including when a TUI hides the cursor shape.
    pub input_position: Option<(u16, u16)>,
    pub title: String,
    pub directory: Option<std::sync::Arc<str>>,
    pub scroll_offset: usize,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub modes: Modes,
}

#[derive(Clone, Debug)]
pub struct Cell {
    /// UTF-8 glyph and combining marks. An empty string occupies a blank cell.
    pub text: String,
    pub fg: Rgb,
    pub bg: Rgb,
    pub default_background: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: Option<Underline>,
    pub strikeout: bool,
    /// Lead cell for a two-column glyph.
    pub wide: bool,
    pub wide_spacer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnderlineStyle {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Underline {
    pub style: UnderlineStyle,
    pub color: Option<Rgb>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
}

#[derive(Clone, Copy, Debug)]
pub struct Cursor {
    pub blinking: bool,
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
}

impl Frame {
    /// Overlay uncommitted IME text on this snapshot only. Keep the clause on
    /// the cursor row, shifting it left when it reaches the right margin.
    pub fn show_preedit(&mut self, text: &str, caret_utf16: usize, background: Rgb) {
        self.show_preedit_clause(text, caret_utf16, None, background);
    }

    /// Anchor the candidate list to the active conversion clause. IME offsets are UTF-16 units.
    pub fn show_preedit_clause(
        &mut self,
        text: &str,
        caret_utf16: usize,
        target: Option<std::ops::Range<usize>>,
        background: Rgb,
    ) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;

        let Some((x, y)) = self.input_position else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let cols = usize::from(self.cols);
        let row = usize::from(y) * cols;
        let mut glyphs = text.graphemes(true);
        let width = glyphs.clone().map(|g| g.width().clamp(1, 2)).sum();
        let start = usize::from(x).min(cols.saturating_sub(width));
        let mut units = 0;
        if width > cols {
            let focus = target.clone().unwrap_or(caret_utf16..caret_utf16);
            let mut before = 0;
            let mut through = 0;
            let mut end = 0;
            for glyph in glyphs.clone() {
                if end >= focus.end {
                    break;
                }
                end += glyph.encode_utf16().count();
                through += glyph.width().clamp(1, 2);
                if end <= focus.start {
                    before = through;
                }
            }
            let mut skip = through.saturating_sub(cols).min(before);
            while skip > 0 {
                let Some(glyph) = glyphs.next() else { break };
                skip = skip.saturating_sub(glyph.width().clamp(1, 2));
                units += glyph.encode_utf16().count();
            }
        }
        // Avoid drawing the left half of an underlying wide glyph over the overlay.
        if start > 0 && self.cells[row + start].wide_spacer {
            self.cells[row + start - 1].wide = false;
            self.cells[row + start - 1].text.clear();
        }
        let mut col = start;
        let mut target_col = None;
        for glyph in glyphs {
            let width = glyph.width().clamp(1, 2);
            if col + width > cols {
                break;
            }
            let end = units + glyph.encode_utf16().count();
            let selected = target
                .as_ref()
                .is_some_and(|range| units < range.end && range.start < end);
            if selected {
                target_col.get_or_insert(col);
            }
            for offset in 0..width {
                let cell = &mut self.cells[row + col + offset];
                cell.text.clear();
                if offset == 0 {
                    cell.text.push_str(glyph);
                }
                cell.wide = width == 2 && offset == 0;
                cell.wide_spacer = offset != 0;
                cell.fg = self.cursor_fg;
                cell.bg = background;
                cell.default_background = false;
                cell.bold = false;
                cell.italic = false;
                cell.underline = selected.then_some(Underline {
                    style: UnderlineStyle::Single,
                    color: None,
                });
                cell.strikeout = false;
            }
            col += width;
            units = end;
        }
        self.input_position = Some((target_col.unwrap_or(start) as u16, y));
        self.cursor = None;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
    pub alternate_scroll: bool,
    pub focus_reporting: bool,
    pub mouse_reporting: bool,
}

impl From<TermMode> for Modes {
    fn from(m: TermMode) -> Self {
        Self {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            alternate_screen: m.contains(TermMode::ALT_SCREEN),
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
            focus_reporting: m.contains(TermMode::FOCUS_IN_OUT),
            mouse_reporting: m.intersects(TermMode::MOUSE_MODE),
        }
    }
}

const ANSI: [u32; 16] = [
    0x17191d, 0xcd5555, 0x75b66e, 0xd5b86b, 0x648dd4, 0xb080c7, 0x67b7bc, 0xc5c8cc, 0x737780,
    0xf07878, 0x9ad794, 0xf5d78a, 0x92b6f2, 0xd8a6e4, 0x97dde0, 0xf3f4f6,
];

fn rgb(n: u32) -> Rgb {
    Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    }
}

pub(crate) fn palette(colors: &Colors, configured: &Colors, i: usize) -> Rgb {
    if let Some(c) = colors[i].or(configured[i]) {
        return c;
    }
    match i {
        0..16 => rgb(ANSI[i]),
        16..232 => {
            let j = i - 16;
            let v = [0, 95, 135, 175, 215, 255];
            Rgb {
                r: v[j / 36],
                g: v[(j / 6) % 6],
                b: v[j % 6],
            }
        }
        232..=255 => {
            let v = (8 + (i - 232) * 10) as u8;
            Rgb { r: v, g: v, b: v }
        }
        257 => rgb(0x14161a),
        258 => palette(colors, configured, 256),
        259..=266 => palette(colors, configured, i - 259) * 0.66,
        268 => palette(colors, configured, NamedColor::Foreground as usize) * 0.66,
        _ => rgb(0xd8dbe1),
    }
}

fn resolve(colors: &Colors, configured: &Colors, color: Color) -> Rgb {
    match color {
        Color::Named(n) => palette(colors, configured, n as usize),
        Color::Indexed(i) => palette(colors, configured, i as usize),
        Color::Spec(c) => c,
    }
}

impl Screen {
    pub(crate) fn frame(&self) -> Frame {
        let content = self.term.renderable_content();
        let rows = self.term.screen_lines() as u16;
        let c = content.cursor;
        let row = c.point.line.0 + content.display_offset as i32;
        let cursor =
            (c.shape != VtShape::Hidden && (0..i32::from(rows)).contains(&row)).then_some(Cursor {
                row: row as u16,
                blinking: self.term.cursor_style().blinking,
                col: c.point.column.0 as u16,
                shape: match c.shape {
                    VtShape::Beam => CursorShape::Beam,
                    VtShape::Underline => CursorShape::Underline,
                    _ => CursorShape::Block,
                },
            });
        let colors = content.colors;
        let cells = content
            .display_iter
            .map(|c| {
                let flags = c.flags;
                let mut fg = resolve(colors, &self.configured_colors, c.fg);
                let mut bg = resolve(colors, &self.configured_colors, c.bg);
                if flags.contains(Flags::DIM) {
                    fg = fg * 0.66;
                }
                if flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let visible = !flags.contains(Flags::HIDDEN);
                let mut text = String::new();
                if visible && (c.c != ' ' || c.zerowidth().is_some_and(|s| !s.is_empty())) {
                    text.push(c.c);
                    if let Some(extra) = c.zerowidth() {
                        text.extend(extra);
                    }
                }
                let background = if flags.contains(Flags::INVERSE) {
                    c.fg
                } else {
                    c.bg
                };
                Cell {
                    text,
                    fg,
                    bg,
                    default_background: background == Color::Named(NamedColor::Background),
                    bold: flags.contains(Flags::BOLD),
                    italic: flags.contains(Flags::ITALIC),
                    underline: (visible && flags.intersects(Flags::ALL_UNDERLINES)).then(|| {
                        let style = match flags & Flags::ALL_UNDERLINES {
                            Flags::DOUBLE_UNDERLINE => UnderlineStyle::Double,
                            Flags::UNDERCURL => UnderlineStyle::Curly,
                            Flags::DOTTED_UNDERLINE => UnderlineStyle::Dotted,
                            Flags::DASHED_UNDERLINE => UnderlineStyle::Dashed,
                            _ => UnderlineStyle::Single,
                        };
                        Underline {
                            style,
                            color: c
                                .underline_color()
                                .map(|v| resolve(colors, &self.configured_colors, v)),
                        }
                    }),
                    strikeout: visible && flags.contains(Flags::STRIKEOUT),
                    wide: flags.contains(Flags::WIDE_CHAR),
                    wide_spacer: flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
                }
            })
            .collect();
        let cursor_bg = palette(colors, &self.configured_colors, 258);
        let default_bg = palette(colors, &self.configured_colors, 257);
        Frame {
            selection: self.visible_selection(),
            cursor_fg: self.cursor_foreground.unwrap_or(default_bg),
            cursor_bg,
            cursor_border: self.cursor_border.unwrap_or(cursor_bg),
            cols: self.term.columns() as u16,
            rows,
            cells,
            cursor,
            input_position: (0..i32::from(rows))
                .contains(&row)
                .then_some((c.point.column.0 as u16, row as u16)),
            title: self.title.clone(),
            directory: self.directory.display.clone(),
            scroll_offset: content.display_offset,
            default_fg: palette(colors, &self.configured_colors, 256),
            default_bg,
            modes: content.mode.into(),
        }
    }
}
