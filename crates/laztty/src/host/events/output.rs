use super::Host;
use anyhow::Result;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

/// Shell callbacks and pane retirement can each close the window.
pub(super) trait OutputWake {
    fn output_queued(&self) -> &AtomicBool;
    fn poll_notifications(&mut self);
    fn drain_and_retire(&mut self) -> Result<()>;
    fn exiting(&self) -> bool;
    fn refresh_output(&mut self);

    fn handle_output(&mut self) -> Result<()> {
        // The shell callback budget can expire and enqueue another wake during polling.
        self.output_queued().store(false, Ordering::Release);
        self.poll_notifications();
        if self.exiting() {
            return Ok(());
        }
        self.drain_and_retire()?;
        if !self.exiting() {
            self.refresh_output();
        }
        Ok(())
    }
}

impl OutputWake for Host {
    fn output_queued(&self) -> &AtomicBool {
        &self.notifications.queued
    }

    fn poll_notifications(&mut self) {
        self.poll_clipboard();
        self.poll_shell_events();
    }

    fn drain_and_retire(&mut self) -> Result<()> {
        self.session.drain_inactive();
        self.retire_exited()
    }

    fn exiting(&self) -> bool {
        self.exit
    }

    fn refresh_output(&mut self) {
        self.advance_form_anchor(Instant::now());
        self.drain_socket_placements();
        self.update_socket_compositing();
        self.advance_hidden_socket_webview();
        if self.overlay.has_active_search_query() {
            // Coalesce live history rescans until the next snapshot.
            self.timers.arm_search(Instant::now());
        } else {
            self.invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct PendingOutput {
        queued: AtomicBool,
        exit: bool,
        close_in_callback: bool,
        last_pane_exited: bool,
        retire_error: Option<anyhow::Error>,
        drains: usize,
        refreshes: usize,
    }

    impl OutputWake for PendingOutput {
        fn output_queued(&self) -> &AtomicBool {
            &self.queued
        }

        fn poll_notifications(&mut self) {
            // Model TerminalNotifications::wake after exhausting the callback budget.
            assert!(!self.queued.swap(true, Ordering::AcqRel));
            self.exit = self.close_in_callback;
        }

        fn drain_and_retire(&mut self) -> Result<()> {
            self.drains += 1;
            if let Some(error) = self.retire_error.take() {
                return Err(error);
            }
            self.exit = self.last_pane_exited;
            Ok(())
        }

        fn exiting(&self) -> bool {
            self.exit
        }

        fn refresh_output(&mut self) {
            self.refreshes += 1;
        }
    }

    #[test]
    fn output_rearms_during_poll_and_stops_when_the_window_closes() {
        let mut output = PendingOutput {
            queued: AtomicBool::new(true),
            ..Default::default()
        };
        output.handle_output().unwrap();
        assert!(output.queued.load(Ordering::Acquire));
        assert_eq!((output.drains, output.refreshes), (1, 1));

        output.last_pane_exited = true;
        output.handle_output().unwrap();
        assert_eq!((output.drains, output.refreshes), (2, 1));

        let mut closing = PendingOutput {
            queued: AtomicBool::new(true),
            close_in_callback: true,
            ..Default::default()
        };
        closing.handle_output().unwrap();
        assert_eq!((closing.drains, closing.refreshes), (0, 0));
    }

    #[test]
    fn failed_retirement_propagates_before_refresh() {
        let mut output = PendingOutput {
            queued: AtomicBool::new(true),
            retire_error: Some(anyhow::anyhow!("pane resize failed")),
            ..Default::default()
        };
        let error = output.handle_output().unwrap_err();
        assert_eq!(error.to_string(), "pane resize failed");
        assert_eq!(output.refreshes, 0);
    }
}
