use anyhow::{Result, ensure};
use laztty_terminal_api::Rgb;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    foreground: Option<String>,
    background: Option<String>,
    split: Option<String>,
    pane_focus_glow: Option<String>,
    ansi: Option<[String; 8]>,
    brights: Option<[String; 8]>,
    cursor_fg: Option<String>,
    cursor_bg: Option<String>,
    cursor_border: Option<String>,
    selection_fg: Option<String>,
    selection_bg: Option<String>,
    compose_cursor: Option<String>,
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
