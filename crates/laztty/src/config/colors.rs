use anyhow::{Result, ensure};
use laztty_terminal_api::Rgb;

pub struct Colors {
    pub(super) foreground: Option<String>,
    pub(super) background: Option<String>,
    pub(super) split: Option<String>,
    pub(super) pane_focus_glow: Option<String>,
    pub(super) ansi: Option<[String; 8]>,
    pub(super) brights: Option<[String; 8]>,
    pub(super) cursor_fg: Option<String>,
    pub(super) cursor_bg: Option<String>,
    pub(super) cursor_border: Option<String>,
    pub(super) selection_fg: Option<String>,
    pub(super) selection_bg: Option<String>,
    pub(super) compose_cursor: Option<String>,
}

impl Default for Colors {
    fn default() -> Self {
        use laztty_terminal_api::default_colors as d;
        let ansi = |offset: usize| std::array::from_fn(|i| hex(d::ANSI[offset + i]));
        Self {
            foreground: Some(hex(d::FOREGROUND)),
            background: Some(hex(d::BACKGROUND)),
            split: Some(hex(d::SPLIT)),
            pane_focus_glow: None,
            ansi: Some(ansi(0)),
            brights: Some(ansi(8)),
            cursor_fg: Some(hex(d::CURSOR_TEXT)),
            cursor_bg: Some(hex(d::CURSOR)),
            cursor_border: Some(hex(d::CURSOR_BORDER)),
            compose_cursor: Some(hex(d::COMPOSE_CURSOR)),
            selection_fg: Some(hex(d::SELECTION_FOREGROUND)),
            selection_bg: Some(hex(d::SELECTION_BACKGROUND)),
        }
    }
}

fn hex(color: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

#[derive(Default, PartialEq, Eq)]
pub struct Palette {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub split: Option<Rgb>,
    pane_focus_glow: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    pub cursor_fg: Option<Rgb>,
    pub cursor_bg: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
    pub selection_fg: Option<Rgb>,
    pub selection_bg: Option<Rgb>,
    pub compose_cursor: Option<Rgb>,
}

impl Palette {
    pub fn pane_focus_glow(&self) -> Rgb {
        self.pane_focus_glow
            .unwrap_or(laztty_render::DEFAULT_PANE_FOCUS_GLOW)
    }
}

pub(crate) fn parse_rgb(s: &str) -> Result<Rgb> {
    ensure!(
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid color {s:?}, expected #RRGGBB"
    );
    let n = u32::from_str_radix(&s[1..], 16)?;
    Ok(Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    })
}

impl Colors {
    pub fn palette(self) -> Result<Palette> {
        let mut palette = Palette {
            foreground: self.foreground.as_deref().map(parse_rgb).transpose()?,
            background: self.background.as_deref().map(parse_rgb).transpose()?,
            split: self.split.as_deref().map(parse_rgb).transpose()?,
            pane_focus_glow: self.pane_focus_glow.as_deref().map(parse_rgb).transpose()?,
            cursor_fg: self.cursor_fg.as_deref().map(parse_rgb).transpose()?,
            cursor_bg: self.cursor_bg.as_deref().map(parse_rgb).transpose()?,
            cursor_border: self.cursor_border.as_deref().map(parse_rgb).transpose()?,
            selection_fg: self.selection_fg.as_deref().map(parse_rgb).transpose()?,
            selection_bg: self.selection_bg.as_deref().map(parse_rgb).transpose()?,
            compose_cursor: self.compose_cursor.as_deref().map(parse_rgb).transpose()?,
            ..Default::default()
        };
        for (start, colors) in [(0, self.ansi), (8, self.brights)] {
            if let Some(colors) = colors {
                for (i, color) in colors.into_iter().enumerate() {
                    palette.ansi[start + i] = Some(parse_rgb(&color)?);
                }
            }
        }
        Ok(palette)
    }
}
