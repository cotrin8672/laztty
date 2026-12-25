//! Dark/light reports for `CSI ? 996 n` and mode 2031.
//!
//! The report follows the pane's current default background, so a program sees
//! the same answer that its colors show, including after its own OSC 11.
use super::{Effects, NativeTerminal};
use libghostty_vt::{
    Terminal,
    color::Rgb,
    effect,
    mode::{Kind, Mode},
    report::ColorScheme,
};

/// DECSET 2031: the program asks for a report whenever the terminal's colors change.
pub(super) const REPORT_COLOR_SCHEME: Mode = Mode::new(2031, Kind::Dec);

/// Ghostty's rule: a background is light when its perceived luminance exceeds 0.5.
fn scheme_for(background: Rgb) -> ColorScheme {
    if background.perceived_luminance() > 0.5 {
        ColorScheme::Light
    } else {
        ColorScheme::Dark
    }
}

fn current_scheme(terminal: &Terminal<'_>) -> Option<ColorScheme> {
    terminal.bg_color().ok().flatten().map(scheme_for)
}

impl effect::OnColorScheme for Effects {
    fn on_color_scheme(&mut self, terminal: &Terminal<'_>) -> Option<ColorScheme> {
        current_scheme(terminal)
    }
}

impl NativeTerminal {
    /// The unsolicited report for a program that enabled mode 2031. Call it
    /// after the configured colors change, not after the program's own OSC.
    pub fn color_scheme_change_report(&self) -> Option<Vec<u8>> {
        if !self.inner.mode(REPORT_COLOR_SCHEME).unwrap_or(false) {
            return None;
        }
        let mut buf = [0; 16];
        let len = current_scheme(&self.inner)?.encode(&mut buf).ok()?;
        Some(buf[..len].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::NativeEvent;
    use proptest::prelude::*;

    const DARK: &[u8] = b"\x1b[?997;1n";
    const LIGHT: &[u8] = b"\x1b[?997;2n";

    fn terminal(background: crate::Rgb) -> NativeTerminal {
        let mut terminal = NativeTerminal::new(20, 4).unwrap();
        let palette = [crate::Rgb { r: 0, g: 0, b: 0 }; 256];
        let foreground = crate::Rgb {
            r: 0x80,
            g: 0x80,
            b: 0x80,
        };
        terminal.set_colors(&palette, foreground, background, None);
        terminal
    }

    fn rgb(r: u8, g: u8, b: u8) -> crate::Rgb {
        crate::Rgb { r, g, b }
    }

    fn replies(terminal: &mut NativeTerminal, input: &[u8]) -> Vec<Vec<u8>> {
        terminal.write(input);
        terminal
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                NativeEvent::PtyWrite(bytes) => Some(bytes),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn query_reports_the_scheme_of_the_current_background() {
        let mut dark = terminal(rgb(0x16, 0x18, 0x1a));
        assert_eq!(replies(&mut dark, b"\x1b[?996n"), [DARK]);
        let mut light = terminal(rgb(0xfa, 0xfa, 0xf8));
        assert_eq!(replies(&mut light, b"\x1b[?996n"), [LIGHT]);
        // A program's own background counts, and its reset restores the default.
        assert_eq!(
            replies(&mut dark, b"\x1b]11;#ffffff\x07\x1b[?996n"),
            [LIGHT]
        );
        assert_eq!(replies(&mut dark, b"\x1b]111\x07\x1b[?996n"), [DARK]);
    }

    #[test]
    fn change_report_needs_mode_2031_and_follows_new_defaults() {
        let mut terminal = terminal(rgb(0x16, 0x18, 0x1a));
        assert_eq!(terminal.color_scheme_change_report(), None);
        assert!(replies(&mut terminal, b"\x1b[?2031h").is_empty());
        assert_eq!(terminal.color_scheme_change_report().as_deref(), Some(DARK));
        let palette = [rgb(0, 0, 0); 256];
        terminal.set_colors(&palette, rgb(0, 0, 0), rgb(0xff, 0xff, 0xff), None);
        assert_eq!(
            terminal.color_scheme_change_report().as_deref(),
            Some(LIGHT)
        );
        // Querying the mode works, and turning it off stops the reports.
        assert_eq!(replies(&mut terminal, b"\x1b[?2031$p"), [b"\x1b[?2031;1$y"]);
        assert!(replies(&mut terminal, b"\x1b[?2031l").is_empty());
        assert_eq!(terminal.color_scheme_change_report(), None);
    }

    #[test]
    fn full_reset_turns_change_reports_off() {
        let mut terminal = terminal(rgb(0x16, 0x18, 0x1a));
        terminal.write(b"\x1b[?2031h\x1bc");
        terminal.take_events();
        assert_eq!(terminal.color_scheme_change_report(), None);
    }

    #[test]
    fn gray_backgrounds_switch_from_dark_to_light_exactly_once() {
        let schemes: Vec<_> = (0..=255u8)
            .map(|v| scheme_for(Rgb { r: v, g: v, b: v }))
            .collect();
        assert_eq!(schemes[0], ColorScheme::Dark);
        assert_eq!(schemes[255], ColorScheme::Light);
        let switches = schemes.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(switches, 1);
    }

    proptest! {
        /// Making any channel brighter never turns a light background dark.
        #[test]
        fn brighter_backgrounds_never_become_dark(
            r in any::<u8>(), g in any::<u8>(), b in any::<u8>(),
            channel in 0usize..3, step in 1u8..=255,
        ) {
            let base = Rgb { r, g, b };
            let mut brighter = base;
            let value = match channel {
                0 => &mut brighter.r,
                1 => &mut brighter.g,
                _ => &mut brighter.b,
            };
            *value = value.saturating_add(step);
            if scheme_for(base) == ColorScheme::Light {
                prop_assert_eq!(scheme_for(brighter), ColorScheme::Light);
            }
        }
    }
}
