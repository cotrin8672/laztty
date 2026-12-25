use anyhow::{Result, ensure};
use laztty_terminal_api::Rgb;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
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
        let mut ansi = [
            "#16181a", "#ff6e5e", "#5eff6c", "#f1ff5e", "#5ea1ff", "#bd5eff", "#5ef1ff", "#ffffff",
        ];
        let normal = ansi.map(String::from);
        ansi[0] = "#3c4048";
        Self {
            foreground: Some("#ffffff".into()),
            background: Some("#16181a".into()),
            split: Some("#7b8496".into()),
            pane_focus_glow: None,
            ansi: Some(normal),
            brights: Some(ansi.map(String::from)),
            cursor_fg: Some("#16181a".into()),
            cursor_bg: Some("#ffffff".into()),
            cursor_border: Some("#ffffff".into()),
            compose_cursor: Some("#ffbd5e".into()),
            selection_fg: Some("#ffffff".into()),
            selection_bg: Some("#3c4048".into()),
        }
    }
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
