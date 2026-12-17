use laztty_terminal_api::{Rgb, TerminalProgress};
use serde::{Deserialize, Deserializer, de};
use std::{borrow::Cow, num::NonZeroU16};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StatusLineOptions {
    #[serde(deserialize_with = "deserialize_color")]
    pub background: Rgb,
    #[serde(deserialize_with = "deserialize_color")]
    pub surface: Rgb,
    #[serde(deserialize_with = "deserialize_color")]
    pub accent: Rgb,
    pub tab_max_width: NonZeroU16,
    pub directory_max_width: NonZeroU16,
}

impl Default for StatusLineOptions {
    fn default() -> Self {
        Self {
            background: Rgb {
                r: 24,
                g: 24,
                b: 37,
            },
            surface: Rgb {
                r: 49,
                g: 50,
                b: 68,
            },
            accent: Rgb {
                r: 137,
                g: 180,
                b: 250,
            },
            tab_max_width: NonZeroU16::new(24).unwrap(),
            directory_max_width: NonZeroU16::new(10).unwrap(),
        }
    }
}

fn deserialize_color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Rgb, D::Error> {
    crate::config::parse_rgb(&String::deserialize(deserializer)?).map_err(de::Error::custom)
}

#[derive(Clone, PartialEq, Eq)]
pub struct TabLabel {
    pub index: usize,
    pub active: bool,
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    pub progress: Option<TerminalProgress>,
    pub ssh_host: Option<String>,
}

#[derive(Default)]
pub struct WindowTitle {
    pane_title: String,
    program_status: Option<String>,
    ssh_host: Option<String>,
}

impl WindowTitle {
    pub fn update(
        &mut self,
        pane_title: &str,
        program_status: Option<&str>,
        ssh_host: Option<&str>,
    ) -> Option<String> {
        if self.pane_title == pane_title
            && self.program_status.as_deref() == program_status
            && self.ssh_host.as_deref() == ssh_host
        {
            return None;
        }
        pane_title.clone_into(&mut self.pane_title);
        self.program_status = program_status.map(str::to_owned);
        self.ssh_host = ssh_host.map(str::to_owned);
        let parts = [
            program_status,
            ssh_host,
            (!pane_title.is_empty()).then_some(pane_title),
            Some("laztty"),
        ];
        Some(parts.into_iter().flatten().collect::<Vec<_>>().join(" — "))
    }
}

/// The label a tab shows: its SSH host and program status, else its directory.
pub(crate) fn tab_title(tab: &TabLabel) -> Cow<'_, str> {
    title_text(
        tab.ssh_host.as_deref(),
        tab.program_status.as_deref(),
        &tab.directory,
    )
}

fn title_text<'a>(
    ssh_host: Option<&'a str>,
    program_status: Option<&'a str>,
    directory: &'a str,
) -> Cow<'a, str> {
    match (ssh_host, program_status) {
        (Some(host), Some(status)) => Cow::Owned(format!("{host} · {status}")),
        (Some(host), None) => Cow::Borrowed(host),
        (None, Some(status)) => Cow::Borrowed(status),
        (None, None) => Cow::Borrowed(
            directory
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(""),
        ),
    }
}

pub(crate) fn shorten(s: &str, limit: usize) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_title_reacts_to_pane_status_without_a_title_change() {
        let mut title = WindowTitle::default();
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title.update("shell", Some("Working 42%"), None).as_deref(),
            Some("Working 42% — shell — laztty"),
        );
        assert_eq!(title.update("shell", Some("Working 42%"), None), None);
        assert_eq!(
            title.update("shell", Some("Blocked"), None).as_deref(),
            Some("Blocked — shell — laztty"),
        );
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title
                .update("shell", Some("Blocked"), Some("lab"))
                .as_deref(),
            Some("Blocked — lab — shell — laztty"),
        );
        assert_eq!(title.update("", None, None).as_deref(), Some("laztty"));
    }
}
