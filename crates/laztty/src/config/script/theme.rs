//! `config({ theme })`: one theme, or `{ light, dark }` chosen by the system appearance.
use crate::config::{self, ExtendedPalette, Theme, ThemeChoice};
use anyhow::{Result, anyhow, bail};
use laztty_terminal_api::Rgb;
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ThemeConfig {
    /// Display name. Built-in themes carry one; laztty does not use it.
    name: Option<String>,
    foreground: Option<String>,
    background: Option<String>,
    palette: Option<PaletteConfig>,
    cursor: Option<String>,
    cursor_text: Option<String>,
    cursor_border: Option<String>,
    selection: Option<SelectionConfig>,
    split: Option<String>,
    pane_focus_glow: Option<String>,
    compose_cursor: Option<String>,
    extended: Option<String>,
    light: Option<Box<ThemeConfig>>,
    dark: Option<Box<ThemeConfig>>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct PaletteConfig {
    black: Option<String>,
    red: Option<String>,
    green: Option<String>,
    yellow: Option<String>,
    blue: Option<String>,
    magenta: Option<String>,
    cyan: Option<String>,
    white: Option<String>,
    bright_black: Option<String>,
    bright_red: Option<String>,
    bright_green: Option<String>,
    bright_yellow: Option<String>,
    bright_blue: Option<String>,
    bright_magenta: Option<String>,
    bright_cyan: Option<String>,
    bright_white: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct SelectionConfig {
    foreground: Option<String>,
    background: Option<String>,
}

fn color(value: Option<String>, field: &str) -> Result<Option<Rgb>> {
    value
        .map(|value| config::parse_rgb(&value).map_err(|error| anyhow!("{field}: {error}")))
        .transpose()
}

fn required(value: Option<String>, field: &str) -> Result<Rgb> {
    color(value, field)?.ok_or_else(|| anyhow!("{field} is required"))
}

impl PaletteConfig {
    fn into_colors(self, path: &str) -> Result<[Rgb; 16]> {
        let entries = [
            ("black", self.black),
            ("red", self.red),
            ("green", self.green),
            ("yellow", self.yellow),
            ("blue", self.blue),
            ("magenta", self.magenta),
            ("cyan", self.cyan),
            ("white", self.white),
            ("brightBlack", self.bright_black),
            ("brightRed", self.bright_red),
            ("brightGreen", self.bright_green),
            ("brightYellow", self.bright_yellow),
            ("brightBlue", self.bright_blue),
            ("brightMagenta", self.bright_magenta),
            ("brightCyan", self.bright_cyan),
            ("brightWhite", self.bright_white),
        ];
        let mut colors = [Rgb { r: 0, g: 0, b: 0 }; 16];
        for (slot, (name, value)) in colors.iter_mut().zip(entries) {
            *slot = required(value, &format!("{path}.{name}"))?;
        }
        Ok(colors)
    }
}

impl ThemeConfig {
    fn has_colors(&self) -> bool {
        self.foreground.is_some()
            || self.background.is_some()
            || self.palette.is_some()
            || self.cursor.is_some()
            || self.cursor_text.is_some()
            || self.cursor_border.is_some()
            || self.selection.is_some()
            || self.split.is_some()
            || self.pane_focus_glow.is_some()
            || self.compose_cursor.is_some()
            || self.extended.is_some()
    }

    fn into_theme(self, path: &str) -> Result<Theme> {
        if self.light.is_some() || self.dark.is_some() {
            bail!("{path} cannot contain another light/dark pair");
        }
        let _ = self.name;
        let palette = self
            .palette
            .ok_or_else(|| anyhow!("{path}.palette is required"))?
            .into_colors(&format!("{path}.palette"))?;
        let (selection_foreground, selection_background) = match self.selection {
            Some(selection) => (
                color(
                    selection.foreground,
                    &format!("{path}.selection.foreground"),
                )?,
                Some(required(
                    selection.background,
                    &format!("{path}.selection.background"),
                )?),
            ),
            None => (None, None),
        };
        Ok(Theme {
            foreground: required(self.foreground, &format!("{path}.foreground"))?,
            background: required(self.background, &format!("{path}.background"))?,
            palette,
            cursor: color(self.cursor, &format!("{path}.cursor"))?,
            cursor_text: color(self.cursor_text, &format!("{path}.cursorText"))?,
            cursor_border: color(self.cursor_border, &format!("{path}.cursorBorder"))?,
            selection_foreground,
            selection_background,
            split: color(self.split, &format!("{path}.split"))?,
            pane_focus_glow: color(self.pane_focus_glow, &format!("{path}.paneFocusGlow"))?,
            compose_cursor: color(self.compose_cursor, &format!("{path}.composeCursor"))?,
            extended: match self.extended.as_deref() {
                None | Some("xterm") => ExtendedPalette::Xterm,
                Some("generate") => ExtendedPalette::Generate,
                Some(other) => {
                    bail!("{path}.extended expects 'xterm' or 'generate', got {other:?}")
                }
            },
        })
    }

    pub(super) fn into_choice(mut self) -> Result<ThemeChoice> {
        match (self.light.take(), self.dark.take()) {
            (None, None) => Ok(ThemeChoice::Single(Box::new(self.into_theme("theme")?))),
            (Some(light), Some(dark)) => {
                if self.name.is_some() || self.has_colors() {
                    bail!("theme with light and dark takes no other fields");
                }
                Ok(ThemeChoice::Pair {
                    light: Box::new(light.into_theme("theme.light")?),
                    dark: Box::new(dark.into_theme("theme.dark")?),
                })
            }
            (Some(_), None) => bail!("theme.dark is required with theme.light"),
            (None, Some(_)) => bail!("theme.light is required with theme.dark"),
        }
    }
}
