use super::{Effects, NativeTerminal};
use crate::ghostty::{check, command_results::SemanticPrompt};
use crate::program_status::ProgramStatusReport;
use crate::{ProgressState, TerminalProgress};
use anyhow::Result;
use ghostty_vt_rs_sys as vt;
use std::{ffi::c_void, ptr::from_mut, slice};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativeEvent {
    PtyWrite(Vec<u8>),
    Title(String),
    ResetTitle,
    Directory(String),
    ProgramStatus(ProgramStatusReport),
    Progress(Option<TerminalProgress>),
    SemanticPrompt(SemanticPrompt),
    Bell,
}

const _: vt::TerminalWritePtyFn = Some(write_pty);
const _: vt::TerminalTitleChangedFn = Some(title_changed);
const _: vt::TerminalPwdChangedFn = Some(pwd_changed);
const _: vt::TerminalProgramStatusFn = Some(program_status);
const _: vt::TerminalProgressReportFn = Some(progress);
const _: vt::TerminalSemanticPromptFn = Some(semantic_prompt);
const _: vt::TerminalResetFn = Some(reset);
const _: vt::TerminalBellFn = Some(bell);
const _: vt::TerminalSizeFn = Some(size);

impl NativeTerminal {
    pub(super) fn install_event_callbacks(&mut self) -> Result<()> {
        for (option, callback, context) in [
            (
                vt::TerminalOption::WRITE_PTY,
                write_pty as *const c_void,
                "set PTY write callback",
            ),
            (
                vt::TerminalOption::TITLE_CHANGED,
                title_changed as *const c_void,
                "set title callback",
            ),
            (
                vt::TerminalOption::PWD_CHANGED,
                pwd_changed as *const c_void,
                "set directory callback",
            ),
            (
                vt::TerminalOption::PROGRAM_STATUS,
                program_status as *const c_void,
                "set program status callback",
            ),
            (
                vt::TerminalOption::PROGRESS_REPORT,
                progress as *const c_void,
                "set progress report callback",
            ),
            (
                vt::TerminalOption::SEMANTIC_PROMPT,
                semantic_prompt as *const c_void,
                "set semantic prompt callback",
            ),
            (
                vt::TerminalOption::RESET,
                reset as *const c_void,
                "set terminal reset callback",
            ),
            (
                vt::TerminalOption::BELL,
                bell as *const c_void,
                "set bell callback",
            ),
            (
                vt::TerminalOption::SIZE,
                size as *const c_void,
                "set size callback",
            ),
        ] {
            // SAFETY: Each selector is paired with its declared C callback.
            // The terminal owns userdata through its synchronous invocations.
            check(
                unsafe { vt::ghostty_terminal_set(self.raw(), option, callback) },
                context,
            )?;
        }
        Ok(())
    }

    pub(in crate::ghostty) fn take_events(&mut self) -> Vec<NativeEvent> {
        self.effects().events.take()
    }

    pub(in crate::ghostty) fn reset_event_pending(&self) -> bool {
        matches!(
            self.effects().events.borrow().last(),
            Some(NativeEvent::ResetTitle)
        )
    }

    pub(in crate::ghostty) fn win32_input(&self) -> bool {
        self.effects().win32_input.get()
    }

    pub(in crate::ghostty) fn set_win32_input(&mut self, enabled: bool) {
        self.effects().win32_input.set(enabled);
    }
}

unsafe extern "C" fn write_pty(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    bytes: *const u8,
    len: usize,
) {
    // SAFETY: The callback receives the terminal's live Effects allocation.
    let Some(effects) = (unsafe { userdata.cast::<Effects>().as_ref() }) else {
        return;
    };
    if len == 0 || bytes.is_null() || len > isize::MAX as usize {
        return;
    }
    // SAFETY: The response slice is valid for the callback. Copy it now.
    let bytes = unsafe { slice::from_raw_parts(bytes, len) };
    let bytes = match bytes {
        b"\x1b[?9001;0$y" if effects.win32_input.get() => b"\x1b[?9001;1$y",
        b"\x1b[?9001;0$y" => b"\x1b[?9001;2$y",
        _ => bytes,
    };
    effects
        .events
        .borrow_mut()
        .push(NativeEvent::PtyWrite(bytes.to_vec()));
}

enum TextProperty {
    Title,
    Directory,
}

unsafe fn text_event(terminal: vt::Terminal, userdata: *mut c_void, property: TextProperty) {
    // SAFETY: The callback receives the terminal's live Effects allocation.
    let Some(effects) = (unsafe { userdata.cast::<Effects>().as_ref() }) else {
        return;
    };
    let mut value = vt::String::default();
    let field = match property {
        TextProperty::Title => vt::TerminalData::TITLE,
        TextProperty::Directory => vt::TerminalData::PWD,
    };
    // SAFETY: These read-only fields write GhosttyString, and the callback
    // documentation permits reading them synchronously from the terminal.
    let status = unsafe { vt::ghostty_terminal_get(terminal, field, from_mut(&mut value).cast()) };
    if status != vt::Result::SUCCESS || value.len > isize::MAX as usize {
        return;
    }
    let text = if value.len == 0 {
        &[]
    } else if value.ptr.is_null() {
        return;
    } else {
        // SAFETY: The property borrows terminal memory. Nothing below mutates
        // Ghostty and all event fields are copied before the callback returns.
        unsafe { slice::from_raw_parts(value.ptr, value.len) }
    };
    let event = match property {
        TextProperty::Title => NativeEvent::Title(String::from_utf8_lossy(text).into_owned()),
        TextProperty::Directory => {
            let Ok(value) = std::str::from_utf8(text) else {
                return;
            };
            NativeEvent::Directory(value.to_owned())
        }
    };
    effects.events.borrow_mut().push(event);
}

unsafe extern "C" fn title_changed(terminal: vt::Terminal, userdata: *mut c_void) {
    // SAFETY: Forward the live callback arguments to the title property read.
    unsafe { text_event(terminal, userdata, TextProperty::Title) };
}

unsafe extern "C" fn pwd_changed(terminal: vt::Terminal, userdata: *mut c_void) {
    // SAFETY: Forward the live callback arguments to the pwd property read.
    unsafe { text_event(terminal, userdata, TextProperty::Directory) };
}

unsafe extern "C" fn program_status(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    report: *const vt::TerminalProgramStatus,
) {
    // SAFETY: Ghostty passes the live Effects and report for this callback.
    let (Some(effects), Some(report)) =
        (unsafe { (userdata.cast::<Effects>().as_ref(), report.as_ref()) })
    else {
        return;
    };
    // SAFETY: Report strings are valid through the callback, and copied now.
    if let Some(report) = unsafe { ProgramStatusReport::from_native(report) } {
        effects
            .events
            .borrow_mut()
            .push(NativeEvent::ProgramStatus(report));
    }
}

unsafe extern "C" fn bell(_terminal: vt::Terminal, userdata: *mut c_void) {
    // SAFETY: This is the userdata allocation owned by the native terminal.
    if let Some(effects) = unsafe { userdata.cast::<Effects>().as_ref() } {
        effects.events.borrow_mut().push(NativeEvent::Bell);
    }
}

unsafe extern "C" fn progress(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    report: *const vt::TerminalProgressReport,
) {
    // SAFETY: Ghostty passes the live Effects and report for this callback.
    let (Some(effects), Some(report)) =
        (unsafe { (userdata.cast::<Effects>().as_ref(), report.as_ref()) })
    else {
        return;
    };
    let state = match report.state {
        vt::TerminalProgressState::REMOVE => None,
        vt::TerminalProgressState::SET => Some(ProgressState::Normal),
        vt::TerminalProgressState::ERROR => Some(ProgressState::Error),
        vt::TerminalProgressState::INDETERMINATE => Some(ProgressState::Indeterminate),
        vt::TerminalProgressState::PAUSE => Some(ProgressState::Paused),
        _ => return,
    };
    let progress = state.map(|state| TerminalProgress {
        state,
        percent: u8::try_from(report.progress)
            .ok()
            .filter(|&percent| percent <= 100),
    });
    effects
        .events
        .borrow_mut()
        .push(NativeEvent::Progress(progress));
}

unsafe extern "C" fn semantic_prompt(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    event: *const vt::TerminalSemanticPrompt,
) {
    use vt::SemanticPromptKind::{
        GHOSTTY_SEMANTIC_PROMPT_COMMAND_END, GHOSTTY_SEMANTIC_PROMPT_INPUT_START,
        GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START, GHOSTTY_SEMANTIC_PROMPT_PROMPT_START,
    };
    // SAFETY: Ghostty passes these borrowed pointers for the duration of the callback.
    let (Some(effects), Some(event)) =
        (unsafe { (userdata.cast::<Effects>().as_ref(), event.as_ref()) })
    else {
        return;
    };
    let prompt = match event.kind {
        GHOSTTY_SEMANTIC_PROMPT_PROMPT_START
            if event.prompt_kind
                == vt::SemanticPromptPromptKind::GHOSTTY_SEMANTIC_PROMPT_PROMPT_PRIMARY =>
        {
            SemanticPrompt::PrimaryPrompt
        }
        GHOSTTY_SEMANTIC_PROMPT_INPUT_START | GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START => {
            SemanticPrompt::CommandStart
        }
        GHOSTTY_SEMANTIC_PROMPT_COMMAND_END => {
            SemanticPrompt::CommandEnd(event.has_exit_code.then_some(event.exit_code))
        }
        _ => return,
    };
    effects
        .events
        .borrow_mut()
        .push(NativeEvent::SemanticPrompt(prompt));
}

unsafe extern "C" fn reset(_terminal: vt::Terminal, userdata: *mut c_void) {
    // SAFETY: This is the userdata allocation owned by the native terminal.
    if let Some(effects) = unsafe { userdata.cast::<Effects>().as_ref() } {
        effects.win32_input.set(false);
        effects.events.borrow_mut().push(NativeEvent::ResetTitle);
    }
}

unsafe extern "C" fn size(
    terminal: vt::Terminal,
    userdata: *mut c_void,
    output: *mut vt::SizeReportSize,
) -> bool {
    let mut size = vt::SizeReportSize::default();
    // SAFETY: This is the userdata allocation owned by the native terminal.
    if let Some(effects) = unsafe { userdata.cast::<Effects>().as_ref() } {
        (size.cell_width, size.cell_height) = effects.cell_size.get();
    }
    // SAFETY: COLS and ROWS write u16 into storage live through the calls.
    let read = unsafe {
        vt::ghostty_terminal_get(
            terminal,
            vt::TerminalData::COLS,
            from_mut(&mut size.columns).cast(),
        ) == vt::Result::SUCCESS
            && vt::ghostty_terminal_get(
                terminal,
                vt::TerminalData::ROWS,
                from_mut(&mut size.rows).cast(),
            ) == vt::Result::SUCCESS
    };
    if !read || output.is_null() {
        return false;
    }
    // SAFETY: The size callback receives writable storage of the ABI type.
    unsafe { output.write(size) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn native_callbacks_keep_replies_and_events_in_stream_order() {
        let mut terminal = NativeTerminal::new(Size::new(12, 4).unwrap()).unwrap();
        let stream = b"\x1b]2;test title\x07\x07abc\x1b[6n\x1b[18t\x1b]7;file://localhost/C:/a%20b\x07\x1b]9;9;\"C:\\a;b\"\x1b\\\x1bc";
        for part in stream.chunks(2) {
            terminal.write(part);
        }
        let events = terminal.take_events();
        let [
            before_reset @ ..,
            NativeEvent::Progress(None),
            NativeEvent::ProgramStatus(_),
            NativeEvent::ResetTitle,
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
        let mut terminal = NativeTerminal::new(Size::new(12, 4).unwrap()).unwrap();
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
        let mut terminal = NativeTerminal::new(Size::new(12, 4).unwrap()).unwrap();
        terminal.set_win32_input(true);
        terminal.write(b"\x1b[?9001$p\x1bc\x1b[?9001$p");
        let events = terminal.take_events();
        let [
            before_reset,
            NativeEvent::Progress(None),
            NativeEvent::ProgramStatus(_),
            NativeEvent::ResetTitle,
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
        let mut terminal = NativeTerminal::new(Size::new(12, 4).unwrap()).unwrap();
        terminal.effects().cell_size.set((8, 16));
        terminal.write(b"\x1b[14t\x1b[16t\x1b[?2048h");
        assert_eq!(
            terminal.take_events(),
            [
                NativeEvent::PtyWrite(b"\x1b[4;64;96t".to_vec()),
                NativeEvent::PtyWrite(b"\x1b[6;16;8t".to_vec()),
                NativeEvent::PtyWrite(b"\x1b[48;4;12;64;96t".to_vec()),
            ]
        );
        terminal.resize(Size::new(16, 5).unwrap()).unwrap();
        assert_eq!(
            terminal.take_events(),
            [NativeEvent::PtyWrite(b"\x1b[48;5;16;80;128t".to_vec())]
        );
    }
}
