use super::{Host, PaneId, TerminalNotifications};
use laztty_core::ClipboardReadRequest;
use std::sync::Mutex;

/// The latest OSC 52 query from any pane. A newer query replaces and so
/// releases an older one before the window has seen it.
#[derive(Default)]
pub(super) struct PendingRead(Mutex<Option<(PaneId, ClipboardReadRequest)>>);

impl PendingRead {
    pub(super) fn replace(&self, pane: PaneId, request: ClipboardReadRequest) {
        let previous = self.0.lock().unwrap().replace((pane, request));
        drop(previous);
    }

    fn take(&self) -> Option<(PaneId, ClipboardReadRequest)> {
        self.0.lock().unwrap().take()
    }
}

impl TerminalNotifications {
    pub(super) fn take_clipboard_read(&self) -> Option<(PaneId, ClipboardReadRequest)> {
        self.clipboard_read.take()
    }
}

impl Host {
    /// Apply OSC 52 writes, then decide queries from the focused active pane.
    /// The dialog runs on its own thread, so output and redraw continue.
    pub(super) fn poll_clipboard(&mut self) {
        self.notifications.apply_clipboard(self.hwnd);
        let answered = self.clipboard_reads.poll();
        let immediate = self
            .notifications
            .take_clipboard_read()
            .and_then(|(pane, request)| {
                let eligible = self.focused && pane == self.session.active_id();
                let notifications = self.notifications.clone();
                self.clipboard_reads.offer(
                    self.options.clipboard_read,
                    eligible,
                    (pane, request),
                    || crate::clipboard::ask_read(move || notifications.wake()),
                )
            });
        for ((pane, request), allowed) in answered.into_iter().chain(immediate) {
            // The dialog may have taken the focus; the pane must still be active.
            if allowed
                && pane == self.session.active_id()
                && let Some(text) =
                    crate::clipboard::get(self.notifications.clipboard_hwnd(self.hwnd))
            {
                request.answer(text);
            }
        }
    }
}
