use super::{Host, PaneId};
use laztty_core::ClipboardReadRequest;
use laztty_core::lock_or_recover;
use std::sync::Mutex;

/// The latest OSC 52 query from any pane. A newer query replaces and so
/// releases an older one before the window has seen it.
#[derive(Default)]
pub(super) struct PendingRead(Mutex<Option<(PaneId, ClipboardReadRequest)>>);

impl PendingRead {
    pub(super) fn replace(&self, pane: PaneId, request: ClipboardReadRequest) {
        let previous = lock_or_recover(&self.0).replace((pane, request));
        drop(previous);
    }

    fn take(&self) -> Option<(PaneId, ClipboardReadRequest)> {
        lock_or_recover(&self.0).take()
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
            .clipboard_read
            .take()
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
