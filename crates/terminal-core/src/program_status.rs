use laztty_ghostty::{
    ProgramStatusRecord as Record, ProgramStatusReport, ProgramStatusState as State,
};
use regex::Regex;
use std::{borrow::Cow, cell::OnceCell, collections::VecDeque, fmt::Write as _, sync::LazyLock};

const MAX_RECORDS: usize = 256;

// Disarm invisible formatting and separators in tab and window titles while
// preserving the joiners used in scripts and emoji.
static HIDDEN_FORMAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[[\p{Cf}\p{Zl}\p{Zp}]--[\u{200c}\u{200d}]]")
        .expect("valid Unicode format character classes")
});

fn label(state: State) -> &'static str {
    match state {
        State::Idle => "Idle",
        State::Done => "Done",
        State::Working => "Working",
        State::Error => "Error",
        State::Blocked => "Blocked",
    }
}

#[derive(Default)]
pub(crate) struct ProgramStatuses {
    // Least recently updated first, most recently updated last.
    records: VecDeque<(String, Record)>,
    cached_summary: OnceCell<Option<String>>,
}

impl ProgramStatuses {
    pub(crate) fn report(&mut self, report: ProgramStatusReport) {
        self.cached_summary.take();
        let ProgramStatusReport { id, record } = report;
        let Some(mut record) = record else {
            if id.is_empty() {
                self.records.clear();
            } else {
                self.records.retain(|(other, _)| {
                    other != &id
                        && !other
                            .strip_prefix(&id)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                });
            }
            return;
        };
        record.title = display_text(record.title);
        record.message = display_text(record.message);
        if let Some(index) = self.records.iter().position(|(other, _)| other == &id) {
            self.records.remove(index);
        } else if self.records.len() == MAX_RECORDS {
            self.records.pop_front();
        }
        self.records.push_back((id, record));
    }

    pub(crate) fn expire_transient(&mut self) {
        self.cached_summary.take();
        self.records
            .retain(|(_, record)| !matches!(record.state, State::Working | State::Blocked));
    }

    pub(crate) fn summary(&self) -> Option<String> {
        self.cached_summary
            .get_or_init(|| self.build_summary())
            .clone()
    }

    fn build_summary(&self) -> Option<String> {
        // max_by_key takes the last record in a tie, the most recent report.
        let (id, record) = self.records.iter().max_by_key(|(_, record)| record.state)?;
        let mut summary = label(record.state).to_owned();
        if let Some(kind) = record.kind {
            let _ = write!(summary, " ({kind})");
        }
        if let Some(progress) = record.progress {
            let _ = write!(summary, " {progress}%");
        }
        let title = record.title.trim();
        let label = if title.is_empty() {
            self.app_for(id, record).unwrap_or(id)
        } else {
            title
        };
        for text in [label, record.message.trim()] {
            if !text.is_empty() {
                summary.push_str(" — ");
                summary.push_str(text);
            }
        }
        Some(summary)
    }

    fn app_for<'a>(&'a self, mut id: &str, record: &'a Record) -> Option<&'a str> {
        if !record.app.is_empty() {
            return Some(&record.app);
        }
        while !id.is_empty() {
            id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
            if let Some((_, parent)) = self
                .records
                .iter()
                .find(|(other, parent)| other == id && !parent.app.is_empty())
            {
                return Some(&parent.app);
            }
        }
        None
    }
}

fn display_text(text: String) -> String {
    match HIDDEN_FORMAT.replace_all(&text, "") {
        Cow::Borrowed(_) => text,
        Cow::Owned(cleaned) => cleaned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Size};

    fn report(state: Option<State>, id: &str, app: &str) -> ProgramStatusReport {
        ProgramStatusReport {
            id: id.into(),
            record: state.map(|state| Record {
                state,
                kind: None,
                progress: None,
                app: app.into(),
                title: String::new(),
                message: String::new(),
            }),
        }
    }

    #[test]
    fn replacement_drops_old_fields_and_uses_the_nearest_app() {
        let mut statuses = ProgramStatuses::default();
        statuses.report(report(Some(State::Idle), "", "deploy"));
        statuses.report(report(Some(State::Idle), "build", "cargo"));
        let blocked = ProgramStatusReport {
            id: "build/tests".into(),
            record: Some(Record {
                state: State::Blocked,
                kind: Some("permission"),
                progress: Some(42),
                app: String::new(),
                title: "Test run".into(),
                message: "Deploy?".into(),
            }),
        };
        statuses.report(blocked);
        assert_eq!(
            statuses.summary().as_deref(),
            Some("Blocked (permission) 42% — Test run — Deploy?")
        );

        statuses.report(report(Some(State::Working), "build/tests", ""));
        assert_eq!(statuses.summary().as_deref(), Some("Working — cargo"));
        statuses.report(report(Some(State::Idle), "build", ""));
        assert_eq!(statuses.summary().as_deref(), Some("Working — deploy"));
    }

    #[test]
    fn clear_removes_only_the_named_subtree_or_all_for_the_root() {
        let mut statuses = ProgramStatuses::default();
        statuses.report(report(Some(State::Blocked), "build/tests/unit", ""));
        statuses.report(report(Some(State::Done), "build/tests", ""));
        statuses.report(report(Some(State::Working), "build/tests-old", "cargo"));
        statuses.report(report(None, "build/tests", ""));
        assert_eq!(statuses.records.len(), 1);
        assert_eq!(statuses.summary().as_deref(), Some("Working — cargo"));
        statuses.report(report(None, "", ""));
        assert!(statuses.summary().is_none());
    }

    #[test]
    fn expiry_preserves_results_and_idle_records() {
        let mut statuses = ProgramStatuses::default();
        statuses.report(report(Some(State::Idle), "", "shell"));
        statuses.report(report(Some(State::Error), "lint", "clippy"));
        statuses.report(report(Some(State::Done), "build", "cargo"));
        statuses.report(report(Some(State::Working), "tests", ""));
        statuses.report(report(Some(State::Blocked), "deploy", ""));
        statuses.expire_transient();
        assert_eq!(statuses.records.len(), 3);
        assert_eq!(statuses.summary().as_deref(), Some("Error — clippy"));
    }

    #[test]
    fn capacity_evicts_the_least_recently_updated_record() {
        let mut statuses = ProgramStatuses::default();
        for index in 0..MAX_RECORDS {
            statuses.report(report(Some(State::Done), &index.to_string(), ""));
        }
        statuses.report(report(Some(State::Done), "0", ""));
        assert_eq!(statuses.summary().as_deref(), Some("Done — 0"));
        statuses.report(report(Some(State::Done), "latest", ""));
        assert_eq!(statuses.records.len(), MAX_RECORDS);
        assert_eq!(statuses.records.front().unwrap().0, "2");
        assert_eq!(statuses.summary().as_deref(), Some("Done — latest"));
    }

    #[test]
    fn strips_direction_overrides_and_separators_from_status_labels() {
        assert_eq!(
            display_text("Build\u{202e}\u{2067}\u{2069}\u{2028} ready".to_owned()),
            "Build ready"
        );
        assert_eq!(
            display_text("👩\u{200d}💻 e\u{301}".to_owned()),
            "👩‍💻 e\u{301}"
        );
    }

    #[test]
    fn ghostty_checks_wire_limits_before_replacing_a_record() {
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        screen.write_output(b"\x1b]7501;state=done:app=cargo\x07");
        for body in [
            format!("state=idle:unknown={}", "x".repeat(4096)),
            format!("state=idle:{}=x", "a".repeat(17)),
            format!("state=idle:app={}", "a".repeat(33)),
            format!("state=idle:id={}", "a".repeat(33)),
            format!("state=idle:title={}", "YWFh".repeat(65)),
            format!("state=idle:msg={}", "YWFh".repeat(683)),
            "state=idle:id=a/b/c/d/e/f/g/h/i".to_owned(),
            "state=idle:id=bad//id".to_owned(),
            "state=idle:msg=a".to_owned(),
            "state=idle:msg=AA==".to_owned(),
        ] {
            screen.write_output(format!("\x1b]7501;{body}\x1b\\").as_bytes());
            assert_eq!(screen.program_status.records.len(), 1);
            assert_eq!(
                screen.program_status.summary().as_deref(),
                Some("Done — cargo"),
                "invalid report changed the root record"
            );
        }
        let encoded = format!("{}YWE=", "YWFh".repeat(682));
        screen.write_output(format!("\x1b]7501;state=done:msg={encoded}\x1b\\").as_bytes());
        assert_eq!(
            screen.program_status.summary().unwrap(),
            format!("Done — {}", "a".repeat(2048))
        );
    }
}
