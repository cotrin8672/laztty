use super::{Effects, NativeTerminal};
use crate::{ProgramStatusReport, ProgressState, TerminalProgress};
use libghostty_vt::{Terminal, effect, report::SizeReportSize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticPrompt {
    PrimaryPrompt,
    OutputStart,
    CommandEnd(Option<i32>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum NativeEvent {
    PtyWrite(Vec<u8>),
    Title(String),
    Reset,
    Directory(String),
    ProgramStatus(ProgramStatusReport),
    Progress(Option<TerminalProgress>),
    SemanticPrompt(SemanticPrompt),
    DesktopNotification { title: String, body: String },
    Bell,
}

impl NativeTerminal {
    pub fn take_events(&mut self) -> Vec<NativeEvent> {
        std::mem::take(&mut self.effects_mut().events)
    }

    pub fn reset_event_pending(&self) -> bool {
        matches!(self.effects().events.last(), Some(NativeEvent::Reset))
    }

    pub fn win32_input(&self) -> bool {
        self.effects().win32_input
    }

    pub fn set_win32_input(&mut self, enabled: bool) {
        self.effects_mut().win32_input = enabled;
    }
}

impl effect::OnPtyWrite for Effects {
    fn on_pty_write<'t>(&mut self, _: &'t Terminal<'_>, bytes: &'t [u8]) {
        let bytes = match bytes {
            b"\x1b[?9001;0$y" if self.win32_input => b"\x1b[?9001;1$y",
            b"\x1b[?9001;0$y" => b"\x1b[?9001;2$y",
            bytes => bytes,
        };
        if !bytes.is_empty() {
            self.events.push(NativeEvent::PtyWrite(bytes.to_vec()));
        }
    }
}

impl effect::OnTitleChanged for Effects {
    fn on_title_changed(&mut self, terminal: &Terminal<'_>) {
        if let Ok(title) = terminal.title() {
            self.events.push(NativeEvent::Title(
                String::from_utf8_lossy(title).into_owned(),
            ));
        }
    }
}

impl effect::OnPwdChanged for Effects {
    fn on_pwd_changed(&mut self, terminal: &Terminal<'_>) {
        if let Ok(bytes) = terminal.pwd()
            && let Ok(directory) = std::str::from_utf8(bytes)
        {
            self.events
                .push(NativeEvent::Directory(directory.to_owned()));
        }
    }
}

impl effect::OnProgramStatus for Effects {
    fn on_program_status<'t>(&mut self, _: &'t Terminal<'_>, report: effect::ProgramStatus<'t>) {
        if let Some(report) = ProgramStatusReport::from_native(report) {
            self.events.push(NativeEvent::ProgramStatus(report));
        }
    }
}

impl effect::OnProgressReport for Effects {
    fn on_progress_report<'t>(&mut self, _: &'t Terminal<'_>, report: effect::ProgressReport<'t>) {
        let state = match report.state() {
            Ok(effect::ProgressState::Remove) => None,
            Ok(effect::ProgressState::Set) => Some(ProgressState::Normal),
            Ok(effect::ProgressState::Error) => Some(ProgressState::Error),
            Ok(effect::ProgressState::Indeterminate) => Some(ProgressState::Indeterminate),
            Ok(effect::ProgressState::Pause) => Some(ProgressState::Paused),
            _ => return,
        };
        self.events
            .push(NativeEvent::Progress(state.map(|state| TerminalProgress {
                state,
                percent: report.progress(),
            })));
    }
}

impl effect::OnSemanticPrompt for Effects {
    fn on_semantic_prompt<'t>(&mut self, _: &'t Terminal<'_>, report: effect::SemanticPrompt<'t>) {
        use effect::SemanticPromptKind::{CommandEnd, OutputStart, PromptStart};
        let prompt = match report.kind() {
            Ok(PromptStart) if matches!(report.prompt_kind(), Ok(effect::PromptKind::Primary)) => {
                SemanticPrompt::PrimaryPrompt
            }
            Ok(OutputStart) => SemanticPrompt::OutputStart,
            Ok(CommandEnd) => SemanticPrompt::CommandEnd(report.exit_code()),
            _ => return,
        };
        self.events.push(NativeEvent::SemanticPrompt(prompt));
    }
}

impl effect::OnReset for Effects {
    fn on_reset(&mut self, _: &Terminal<'_>) {
        self.win32_input = false;
        self.events.push(NativeEvent::Reset);
    }
}

fn notification_text(bytes: &[u8], limit: usize) -> String {
    // Read at most three extra bytes to distinguish a valid UTF-8 character
    // across the limit from malformed input. Keep the result within the limit.
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(limit.saturating_add(3))]);
    text[..text.floor_char_boundary(limit)]
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

impl Effects {
    fn desktop_notification_at(&mut self, title: &[u8], body: &[u8], now: Instant) {
        if self
            .last_notification
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return;
        }
        let title = notification_text(title, 256);
        let body = notification_text(body, 1024);
        if !title.is_empty() || !body.is_empty() {
            self.last_notification = Some(now);
            self.events
                .push(NativeEvent::DesktopNotification { title, body });
        }
    }
}

impl effect::OnDesktopNotification for Effects {
    fn on_desktop_notification<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        note: effect::DesktopNotification<'t>,
    ) {
        self.desktop_notification_at(note.title(), note.body(), Instant::now());
    }
}

impl effect::OnBell for Effects {
    fn on_bell(&mut self, _: &Terminal<'_>) {
        self.events.push(NativeEvent::Bell);
    }
}

impl effect::OnSize for Effects {
    fn on_size(&mut self, terminal: &Terminal<'_>) -> Option<SizeReportSize> {
        let (cell_width, cell_height) = self.cell_size;
        Some(SizeReportSize {
            columns: terminal.cols().ok()?,
            rows: terminal.rows().ok()?,
            cell_width,
            cell_height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_callbacks_keep_replies_and_events_in_stream_order() {
        let mut terminal = NativeTerminal::new(12, 4).unwrap();
        let stream = b"\x1b]2;test title\x07\x07abc\x1b[6n\x1b[18t\x1b]7;file://localhost/C:/a%20b\x07\x1b]9;9;\"C:\\a;b\"\x1b\\\x1bc";
        for part in stream.chunks(2) {
            terminal.write(part);
        }
        let events = terminal.take_events();
        let [
            before_reset @ ..,
            NativeEvent::Progress(None),
            NativeEvent::ProgramStatus(_),
            NativeEvent::Reset,
        ] = events.as_slice()
        else {
            panic!("expected a status clear before reset, got {events:?}");
        };
        assert_eq!(
            before_reset,
            [
                NativeEvent::Title("test title".into()),
                NativeEvent::Bell,
                NativeEvent::PtyWrite(b"\x1b[1;4R".to_vec()),
                NativeEvent::PtyWrite(b"\x1b[8;4;12t".to_vec()),
                NativeEvent::Directory("file://localhost/C:/a%20b".into()),
                NativeEvent::Directory("\"C:\\a;b\"".into()),
            ]
        );
        assert!(terminal.take_events().is_empty());
    }

    #[test]
    fn terminal_answers_color_and_status_string_queries_and_ignores_clipboard() {
        let mut terminal = NativeTerminal::new(12, 4).unwrap();
        terminal.write(b"\x1b]10;#123456\x07\x1b]10;?\x07\x1bP$qm\x1b\\\x1b]52;c;?\x07");
        let events = terminal.take_events();
        let [NativeEvent::PtyWrite(color), NativeEvent::PtyWrite(sgr)] = events.as_slice() else {
            panic!("expected two query replies, got {events:?}");
        };
        assert!(
            color.starts_with(b"\x1b]10;rgb:1212/3434/5656"),
            "{color:?}"
        );
        assert_eq!(sgr, b"\x1bP1$r0m\x1b\\");
    }

    #[test]
    fn win32_query_is_answered_once_and_reset_clears_the_mode() {
        let mut terminal = NativeTerminal::new(12, 4).unwrap();
        terminal.set_win32_input(true);
        terminal.write(b"\x1b[?9001$p\x1bc\x1b[?9001$p");
        let events = terminal.take_events();
        let [
            before_reset,
            NativeEvent::Progress(None),
            NativeEvent::ProgramStatus(_),
            NativeEvent::Reset,
            after_reset,
        ] = events.as_slice()
        else {
            panic!("expected a query reply on each side of reset, got {events:?}");
        };
        assert_eq!(
            before_reset,
            &NativeEvent::PtyWrite(b"\x1b[?9001;1$y".to_vec())
        );
        assert_eq!(
            after_reset,
            &NativeEvent::PtyWrite(b"\x1b[?9001;2$y".to_vec())
        );
        assert!(!terminal.win32_input());
    }

    #[test]
    fn pixel_size_queries_and_in_band_resize_use_physical_cell_geometry() {
        let mut terminal = NativeTerminal::new(12, 4).unwrap();
        terminal.set_cell_size(8, 16);
        terminal.write(b"\x1b[14t\x1b[16t\x1b[?2048h");
        assert_eq!(
            terminal.take_events(),
            [
                NativeEvent::PtyWrite(b"\x1b[4;64;96t".to_vec()),
                NativeEvent::PtyWrite(b"\x1b[6;16;8t".to_vec()),
                NativeEvent::PtyWrite(b"\x1b[48;4;12;64;96t".to_vec()),
            ]
        );
        terminal.resize(16, 5).unwrap();
        assert_eq!(
            terminal.take_events(),
            [NativeEvent::PtyWrite(b"\x1b[48;5;16;80;128t".to_vec())]
        );
    }

    #[test]
    fn notification_text_preserves_utf8_boundaries() {
        for limit in [256, 1024] {
            for suffix in ['é', '日', '😀'] {
                for extra in 0..suffix.len_utf8() {
                    let prefix = "a".repeat(limit - suffix.len_utf8() + extra);
                    let source = format!("{prefix}{suffix}after");
                    let expected = if extra == 0 {
                        format!("{prefix}{suffix}")
                    } else {
                        prefix
                    };
                    assert_eq!(notification_text(source.as_bytes(), limit), expected);
                }
            }
            let malformed = vec![0xff; limit];
            assert_eq!(
                notification_text(&malformed, limit),
                "\u{fffd}".repeat(limit / 3)
            );
        }
        assert_eq!(notification_text("a\n\u{0085}b\t".as_bytes(), 16), "ab");
        assert_eq!(notification_text(b"\0\x7f", 16), "");
        assert_eq!(notification_text(b"\xf0\x9f", 16), "\u{fffd}");
    }

    #[test]
    fn notification_limit_recovers_and_empty_events_do_not_consume_it() {
        let mut effects = Effects::default();
        let now = Instant::now();
        // Control-only content is empty after sanitization.
        effects.desktop_notification_at(b"", b"\0\n", now);
        assert!(effects.events.is_empty());
        // Exercise the production title/body byte budgets, not only the helper.
        let title = format!("{}😀", "a".repeat(253));
        let body = format!("{}日", "b".repeat(1021));
        effects.desktop_notification_at(title.as_bytes(), body.as_bytes(), now);
        effects.desktop_notification_at(b"flood", b"drop", now + Duration::from_millis(999));
        assert_eq!(
            effects.events,
            [NativeEvent::DesktopNotification {
                title: "a".repeat(253),
                body,
            }]
        );
        effects.events.clear();
        effects.desktop_notification_at(b"", b"", now + Duration::from_secs(1));
        effects.desktop_notification_at(b"", b"next", now + Duration::from_secs(1));
        assert_eq!(
            effects.events,
            [NativeEvent::DesktopNotification {
                title: String::new(),
                body: "next".into(),
            }]
        );
    }
}
