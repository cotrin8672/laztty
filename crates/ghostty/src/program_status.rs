use libghostty_vt::effect;
use std::str;

// Order from least to most urgent for the single status shown on each pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProgramStatusState {
    Idle,
    Done,
    Working,
    Error,
    Blocked,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProgramStatusRecord {
    pub state: ProgramStatusState,
    pub kind: Option<&'static str>,
    pub progress: Option<u8>,
    pub app: String,
    pub title: String,
    pub message: String,
}

/// An owned report from Ghostty's validated OSC 7501 callback.
#[derive(Debug, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub id: String,
    pub record: Option<ProgramStatusRecord>,
}

impl ProgramStatusReport {
    pub(crate) fn from_native(report: effect::ProgramStatus<'_>) -> Option<Self> {
        use effect::ProgramStatusState as State;
        let id = str::from_utf8(report.id()).ok()?.to_owned();
        let state = match report.state().ok()? {
            State::Idle => ProgramStatusState::Idle,
            State::Working => ProgramStatusState::Working,
            State::Done => ProgramStatusState::Done,
            State::Error => ProgramStatusState::Error,
            State::Blocked => ProgramStatusState::Blocked,
            State::Clear => return Some(Self { id, record: None }),
            _ => return None,
        };
        use effect::ProgramStatusKind as Kind;
        let kind = match report.kind().ok()? {
            Kind::Permission => Some("permission"),
            Kind::Question => Some("question"),
            Kind::Auth => Some("auth"),
            _ => None,
        };
        Some(Self {
            id,
            record: Some(ProgramStatusRecord {
                state,
                kind,
                progress: report.progress(),
                app: str::from_utf8(report.app()).ok()?.to_owned(),
                title: str::from_utf8(report.title()).ok()?.to_owned(),
                message: str::from_utf8(report.message()).ok()?.to_owned(),
            }),
        })
    }
}
