use anyhow::{Result, ensure};
use laztty_terminal_api::Rgb;

/// One color theme: the terminal colors plus the colors laztty draws itself.
/// Optional colors are derived from the required ones (see [`Theme::palette`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub foreground: Rgb,
    pub background: Rgb,
    /// Black, red, green, yellow, blue, magenta, cyan, white, then the bright eight.
    pub palette: [Rgb; 16],
    pub cursor: Option<Rgb>,
    pub cursor_text: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
    pub selection_foreground: Option<Rgb>,
    pub selection_background: Option<Rgb>,
    pub split: Option<Rgb>,
    pub pane_focus_glow: Option<Rgb>,
    pub compose_cursor: Option<Rgb>,
    pub extended: ExtendedPalette,
}

/// Palette indices 16–255.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtendedPalette {
    /// xterm's 6×6×6 cube and gray ramp, the same in every theme.
    #[default]
    Xterm,
    /// Interpolated from the theme's 16 colors and default colors.
    Generate,
}

/// The configured theme: one theme, or a pair chosen by the system appearance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    Single(Box<Theme>),
    Pair { light: Box<Theme>, dark: Box<Theme> },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    Light,
    #[default]
    Dark,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self::Pair {
            light: Box::new(LAZTTY_LIGHT),
            dark: Box::new(LAZTTY_DARK),
        }
    }
}

impl ThemeChoice {
    pub fn theme(&self, appearance: Appearance) -> &Theme {
        match (self, appearance) {
            (Self::Single(theme), _) => theme,
            (Self::Pair { light, .. }, Appearance::Light) => light,
            (Self::Pair { dark, .. }, Appearance::Dark) => dark,
        }
    }

    /// Whether the appearance can change the colors.
    pub fn follows_appearance(&self) -> bool {
        matches!(self, Self::Pair { .. })
    }
}

const fn rgb(n: u32) -> Rgb {
    Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    }
}

const fn palette(colors: [u32; 16]) -> [Rgb; 16] {
    let mut out = [rgb(0); 16];
    let mut i = 0;
    while i < 16 {
        out[i] = rgb(colors[i]);
        i += 1;
    }
    out
}

/// The built-in dark theme. `laztty/themes` exports the same colors as
/// `lazttyDark`; a test keeps the two in step.
pub const LAZTTY_DARK: Theme = {
    // The same constants as the terminal before a config arrives and the
    // placeholder panes, so the default theme cannot drift from them.
    use laztty_terminal_api::default_colors as d;
    Theme {
        foreground: d::FOREGROUND,
        background: d::BACKGROUND,
        palette: d::ANSI,
        cursor: Some(d::CURSOR),
        cursor_text: Some(d::CURSOR_TEXT),
        cursor_border: Some(d::CURSOR_BORDER),
        selection_foreground: Some(d::SELECTION_FOREGROUND),
        selection_background: Some(d::SELECTION_BACKGROUND),
        split: Some(d::SPLIT),
        pane_focus_glow: None,
        compose_cursor: Some(d::COMPOSE_CURSOR),
        extended: ExtendedPalette::Xterm,
    }
};

/// The built-in light theme, `lazttyLight` in `laztty/themes`.
pub const LAZTTY_LIGHT: Theme = Theme {
    foreground: rgb(0x16181a),
    background: rgb(0xfafafa),
    palette: palette([
        0x16181a, 0xd7341e, 0x1f8f2f, 0x8a6d00, 0x1f5fd6, 0x8f3fd6, 0x00808c, 0xc8ccd4, 0x6b7280,
        0xe5533f, 0x2a9d3c, 0xa88600, 0x3a78f0, 0xa65cf0, 0x00a0b0, 0xe4e7ec,
    ]),
    cursor: Some(rgb(0x16181a)),
    cursor_text: Some(rgb(0xfafafa)),
    cursor_border: Some(rgb(0x16181a)),
    selection_foreground: Some(rgb(0x16181a)),
    selection_background: Some(rgb(0xd0d7e2)),
    split: Some(rgb(0x9aa3b2)),
    pane_focus_glow: None,
    compose_cursor: Some(rgb(0xd08000)),
    extended: ExtendedPalette::Xterm,
};

#[derive(Debug, Default, PartialEq, Eq)]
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
    pub generate_extended: bool,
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

impl Theme {
    /// Resolve the optional colors. The cursor follows the foreground, the
    /// text under it the background, the selection uses bright black, the
    /// split line bright black and the IME cursor yellow.
    pub fn palette(&self) -> Palette {
        let cursor = self.cursor.unwrap_or(self.foreground);
        Palette {
            foreground: Some(self.foreground),
            background: Some(self.background),
            split: Some(self.split.unwrap_or(self.palette[8])),
            pane_focus_glow: self.pane_focus_glow,
            ansi: self.palette.map(Some),
            cursor_fg: Some(self.cursor_text.unwrap_or(self.background)),
            cursor_bg: Some(cursor),
            cursor_border: Some(self.cursor_border.unwrap_or(cursor)),
            selection_fg: Some(self.selection_foreground.unwrap_or(self.foreground)),
            selection_bg: Some(self.selection_background.unwrap_or(self.palette[8])),
            compose_cursor: Some(self.compose_cursor.unwrap_or(self.palette[3])),
            generate_extended: self.extended == ExtendedPalette::Generate,
        }
    }
}
