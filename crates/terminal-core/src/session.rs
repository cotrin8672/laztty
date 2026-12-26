mod input;
mod spawn;
mod viewport;

use crate::{CursorShape, Modes, Rgb, TerminalSession, UserVars, worker};
#[cfg(test)]
use crate::{Screen, TerminalEvent};
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::sync::{Arc, mpsc};

impl TerminalSession {
    pub fn program_status_summary(&self) -> Option<String> {
        self.latest_display().program_status.clone()
    }

    pub fn user_vars(&self) -> std::sync::Arc<UserVars> {
        self.latest_display().user_vars.clone()
    }

    pub fn title(&self) -> String {
        self.latest_display().title.clone()
    }

    /// Limit notifications during continuous PTY output to the host display's refresh rate.
    /// Consumers without a display continue receiving changes immediately.
    pub fn set_output_refresh_rate(&self, hz: u32) {
        self.shared.output_interval_ns.store(
            1_000_000_000u32.checked_div(hz).unwrap_or(0),
            Ordering::Relaxed,
        );
    }

    #[cfg(windows)]
    pub fn root_process_id(&self) -> Option<u32> {
        self.interrupt.as_ref().map(|watch| watch.root)
    }

    #[cfg(windows)]
    pub fn running_program(&self, candidates: &[&str]) -> Option<String> {
        self.interrupt.as_ref()?.running_program(candidates)
    }

    pub fn set_default_colors(&self, foreground: Option<Rgb>, background: Option<Rgb>) {
        self.worker.update(true, move |screen| {
            screen.configured_colors.foreground = foreground;
            screen.configured_colors.background = background;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }

    pub fn set_default_cursor(&self, shape: CursorShape, blinking: bool) {
        self.worker.update(true, move |screen| {
            screen.ghostty.set_default_cursor(shape, blinking);
            ((), true)
        });
    }

    pub fn set_cursor_colors(&self, fg: Option<Rgb>, bg: Option<Rgb>, border: Option<Rgb>) {
        self.worker.update(true, move |screen| {
            screen.cursor_foreground = fg;
            screen.configured_colors.cursor = bg;
            screen.cursor_border = border;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }

    /// Set the 16 configured colors. With `generate_extended`, indices
    /// 16–255 are interpolated from them and the default colors.
    pub fn set_ansi_palette(&self, palette: [Option<Rgb>; 16], generate_extended: bool) {
        self.worker.update(true, move |screen| {
            screen.configured_colors.ansi = palette;
            screen.configured_colors.generate_extended = generate_extended;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }

    /// Tell a program that asked for color updates (mode 2031) that the
    /// configured colors changed. Programs re-query the colors they need.
    pub fn report_color_scheme_change(&self) {
        self.worker
            .update_and_reply(|screen| screen.queue_color_scheme_change());
    }

    pub fn modes(&self) -> Modes {
        self.worker
            .try_query(|screen| screen.ghostty.native().modes())
            .unwrap_or_else(|_| self.latest_display().modes)
    }

    pub fn shutdown(&self) {
        #[cfg(windows)]
        if let Some(watch) = &self.interrupt {
            watch.stop();
        }
        if let Some(mut killer) = worker::lock_or_recover(&self.killer).take()
            && !self.exited()
        {
            let _ = killer.kill();
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TerminalSession {
    /// Apply native terminal output in tests that do not own the PTY transport.
    pub fn test_write(&self, bytes: &[u8]) {
        let bytes = bytes.to_vec();
        self.worker.update(false, move |screen| {
            screen.write_output(&bytes);
            ((), true)
        });
    }
}

#[cfg(test)]
impl TerminalSession {
    pub(crate) fn test_session(
        create: impl FnOnce() -> Screen + Send + 'static,
        notify: impl Fn(TerminalEvent) + Send + Sync + 'static,
        input: crossbeam_channel::Receiver<Vec<u8>>,
        writer: mpsc::Sender<Vec<u8>>,
    ) -> Self {
        Self::test_session_with_frame_mode(create, notify, input, writer, crate::FrameMode::Cache)
    }

    pub(crate) fn test_session_with_frame_mode(
        create: impl FnOnce() -> Screen + Send + 'static,
        notify: impl Fn(TerminalEvent) + Send + Sync + 'static,
        input: crossbeam_channel::Receiver<Vec<u8>>,
        writer: mpsc::Sender<Vec<u8>>,
        frame_mode: crate::FrameMode,
    ) -> Self {
        let (worker, shared) = worker::start(
            move || Ok(create()),
            Box::new(notify),
            input,
            writer.clone(),
            frame_mode,
        )
        .unwrap();
        Self {
            #[cfg(windows)]
            interrupt: None,
            shared,
            worker: Arc::new(worker),
            master: Default::default(),
            writer,
            killer: Default::default(),
        }
    }
}
