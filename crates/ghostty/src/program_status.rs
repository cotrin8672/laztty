use crate::vt;
use std::{slice, str};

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
    /// Copy a native report, whose strings expire when the callback returns.
    ///
    /// # Safety
    ///
    /// All nonempty native fields must point to valid bytes for this call.
    pub(crate) unsafe fn from_native(report: &vt::TerminalProgramStatus) -> Option<Self> {
        // SAFETY: All strings come from the live program-status callback.
        let id = unsafe { copy_text(report.id) }?;
        use vt::ProgramStatusState as Native;
        let state = match report.state {
            Native::IDLE => ProgramStatusState::Idle,
            Native::WORKING => ProgramStatusState::Working,
            Native::DONE => ProgramStatusState::Done,
            Native::BLOCKED => ProgramStatusState::Blocked,
            Native::ERROR => ProgramStatusState::Error,
            Native::CLEAR => return Some(Self { id, record: None }),
            _ => return None,
        };
        use vt::ProgramStatusKind as Kind;
        let kind = match report.kind {
            Kind::PERMISSION => Some("permission"),
            Kind::QUESTION => Some("question"),
            Kind::AUTH => Some("auth"),
            _ => None,
        };
        let progress = u8::try_from(report.progress)
            .ok()
            .filter(|&value| value <= 100);
        // SAFETY: These fields have the same lifetime as the id above.
        let (app, title, message) = unsafe {
            (
                copy_text(report.app)?,
                copy_text(report.title)?,
                copy_text(report.message)?,
            )
        };
        Some(Self {
            id,
            record: Some(ProgramStatusRecord {
                state,
                kind,
                progress,
                app,
                title,
                message,
            }),
        })
    }
}

// SAFETY: A nonempty value must refer to a readable string for the call.
unsafe fn copy_text(text: vt::String) -> Option<String> {
    if text.len == 0 {
        return Some(String::new());
    }
    // SAFETY: The caller guarantees valid memory for the native slice.
    let bytes = unsafe { slice::from_raw_parts(text.ptr, text.len) };
    Some(str::from_utf8(bytes).ok()?.to_owned())
}
