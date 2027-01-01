use crate::{
    MatchType, Rgb, ShellEvent, Size, TerminalProgress, UserVars, clipboard, directory, frame,
    ghostty, kitty_drop, multiple_cursors, program_status,
};
use anyhow::Result;
#[cfg(test)]
use std::sync::mpsc;

pub(crate) struct Screen {
    #[cfg(any(test, feature = "test-support"))]
    controls: crate::control_strings::ControlStrings,
    pub(crate) revision: u64,
    pub(crate) last_search: (String, MatchType),
    pub(crate) cursor_foreground: Option<Rgb>,
    pub(crate) cursor_border: Option<Rgb>,
    pub(crate) configured_colors: frame::ConfiguredColors,
    pub(crate) ghostty: ghostty::Terminal,
    pub(crate) title: String,
    pub(crate) directory: directory::Directory,
    pub(crate) user_vars: std::sync::Arc<UserVars>,
    pub(crate) scroll_fraction: f64,
    pub(crate) pty_replies: Vec<Vec<u8>>,
    pub(crate) kitty_drop: kitty_drop::KittyDrop,
    pub(crate) multiple_cursors: multiple_cursors::MultipleCursors,
    pub(crate) clipboard_write: Option<String>,
    pub(crate) clipboard_reads: clipboard::LegacyReads,
    pub(crate) command_running: [bool; 2],
    pub(crate) shell_events: Vec<ShellEvent>,
    pub(crate) program_resume_reports: Vec<Vec<u8>>,
    pub(crate) program_status: program_status::ProgramStatuses,
    pub(crate) progress: Option<TerminalProgress>,
}

impl Screen {
    pub(crate) fn new(size: Size) -> Result<Self> {
        Ok(Self {
            #[cfg(any(test, feature = "test-support"))]
            controls: Default::default(),
            revision: 0,
            last_search: Default::default(),
            cursor_foreground: None,
            cursor_border: None,
            configured_colors: Default::default(),
            ghostty: ghostty::Terminal::new(size)?,
            title: String::new(),
            directory: Default::default(),
            user_vars: Default::default(),
            scroll_fraction: 0.0,
            pty_replies: Vec::new(),
            kitty_drop: Default::default(),
            multiple_cursors: Default::default(),
            clipboard_write: None,
            clipboard_reads: Default::default(),
            command_running: [false; 2],
            shell_events: Vec::new(),
            program_resume_reports: Vec::new(),
            program_status: Default::default(),
            progress: None,
        })
    }

    pub(crate) fn apply_ghostty_colors(&mut self) {
        self.ghostty.set_colors(&self.configured_colors);
    }

    pub(crate) fn observe_render_hold(&mut self) {
        let frame = if self.ghostty.needs_hold_frame() {
            self.collect_native_events();
            self.capture_attached_hold_frames();
            self.ghostty.frame_with_overscan(self, true, true)
        } else {
            None
        };
        self.ghostty.observe_hold(frame);
    }

    pub(crate) fn collect_native_events(&mut self) {
        self.collect_native_events_for_directory(None);
    }

    pub(crate) fn collect_native_events_for_directory(
        &mut self,
        report: Option<directory::DirectoryReport>,
    ) {
        for event in self.ghostty.take_events() {
            self.apply_native_event(event, report);
        }
    }

    fn apply_native_event(
        &mut self,
        event: ghostty::NativeEvent,
        directory_report: Option<directory::DirectoryReport>,
    ) {
        use ghostty::{NativeEvent, SemanticPrompt};
        match event {
            NativeEvent::Title(title) => {
                self.directory.title(&title);
                self.title = title;
            }
            NativeEvent::Reset => {
                self.title.clear();
                self.command_running = [false; 2];
                self.multiple_cursors.reset();
            }
            NativeEvent::Directory(value) => {
                if let Some(report) = directory_report {
                    self.directory.report(report, &value);
                }
            }
            NativeEvent::PtyWrite(bytes) => self.pty_replies.push(bytes),
            NativeEvent::ProgramStatus(report) => self.program_status.report(report),
            NativeEvent::Progress(report) => self.update_progress(report),
            NativeEvent::SemanticPrompt(prompt) => {
                let running =
                    &mut self.command_running[usize::from(self.ghostty.native().alternate())];
                match prompt {
                    SemanticPrompt::PrimaryPrompt => *running = false,
                    SemanticPrompt::OutputStart => *running = true,
                    SemanticPrompt::CommandEnd(exit_code) => {
                        // Nushell can report the previous exit code when it cancels input.
                        if std::mem::take(running)
                            && let Some(exit_code) = exit_code
                        {
                            self.shell_events
                                .push(ShellEvent::CommandFinished { exit_code });
                        }
                    }
                }
            }
            NativeEvent::DesktopNotification { title, body } => self
                .shell_events
                .push(ShellEvent::DesktopNotification { title, body }),
            NativeEvent::Bell => {}
        }
    }

    /// Queue the dark/light report for a program that enabled mode 2031.
    pub(crate) fn queue_color_scheme_change(&mut self) {
        if let Some(report) = self.ghostty.native().color_scheme_change_report() {
            self.pty_replies.push(report);
        }
    }

    pub(crate) fn take_replies(&mut self) -> Vec<Vec<u8>> {
        self.collect_native_events();
        std::mem::take(&mut self.pty_replies)
    }

    #[cfg(test)]
    pub(crate) fn handle_events(&mut self, writer: &mpsc::Sender<Vec<u8>>) {
        for reply in self.take_replies() {
            let _ = writer.send(reply);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn write_output(&mut self, bytes: &[u8]) {
        // Match the PTY worker: one parser for the entire output stream.
        let mut controls = std::mem::take(&mut self.controls);
        controls.advance(self, bytes);
        self.controls = controls;
        self.revision = self.revision.wrapping_add(1);
        self.collect_native_events();
    }
}
