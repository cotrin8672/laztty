use super::{Clipboard, Source};
use crate::{
    clipboard::{ClipboardOwner, get},
    session_pipe::Scope,
};
use anyhow::{Result, ensure};
use laztty_core::{
    ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat, TerminalSession,
    lock_or_recover,
};
use std::sync::Arc;

impl Clipboard {
    pub(in crate::session_server) fn new(scope: Scope) -> Self {
        let owner = (scope == Scope::Logon)
            .then(ClipboardOwner::start)
            .flatten()
            .map(Arc::new);
        Self(Arc::default(), owner)
    }

    pub(in crate::session_server) fn paste(
        &self,
        id: u64,
        pane: u64,
        terminal: &TerminalSession,
    ) -> Result<bool> {
        ensure!(self.focused(id, pane), "paste requires a focused pane");
        let owner = self.1.as_deref();
        let paste = read_paste(
            terminal.clipboard_paste_events(),
            || owner.map(ClipboardOwner::snapshot),
            || get(owner.map_or(std::ptr::null_mut(), ClipboardOwner::hwnd)),
        );
        let Some(paste) = paste else { return Ok(false) };
        let (_, followed) = terminal.follow_attachment_after_input(id, || match paste {
            Paste::Formats(contents) => terminal.paste_clipboard(contents),
            Paste::Text(text) => terminal.paste(&text),
        })?;
        Ok(followed)
    }

    fn focused(&self, id: u64, pane: u64) -> bool {
        lock_or_recover(&self.0)
            .focused
            .iter()
            .rev()
            .find(|view| view.pane == pane)
            .is_some_and(|view| view.id == id)
    }
}

impl Source {
    pub(in crate::session_server) fn backend(&self) -> Option<Arc<dyn ClipboardBackend>> {
        self.clipboard.1.as_ref()?;
        Some(Arc::new(self.clone()))
    }

    fn owner(&self) -> Option<&ClipboardOwner> {
        let pane = *self.pane.get()?;
        let focused = lock_or_recover(&self.clipboard.0)
            .focused
            .iter()
            .any(|view| view.pane == pane);
        self.clipboard.1.as_deref().filter(|_| focused)
    }
}

impl ClipboardBackend for Source {
    fn supports_kitty(&self) -> bool {
        self.clipboard
            .1
            .as_deref()
            .is_some_and(ClipboardBackend::supports_kitty)
    }
    fn handles_osc52_writes(&self) -> bool {
        // Only the receiving window can check that its focus epoch still matches.
        false
    }
    fn formats(&self) -> Vec<&'static str> {
        self.owner()
            .map(ClipboardBackend::formats)
            .unwrap_or_default()
    }
    fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError> {
        self.owner()
            .ok_or(ClipboardError::Unsupported)?
            .write(contents)
    }
}

enum Paste {
    Formats(Vec<ClipboardData>),
    Text(String),
}

fn read_paste(
    events: bool,
    snapshot: impl FnOnce() -> Option<Vec<ClipboardData>>,
    text: impl FnOnce() -> Option<String>,
) -> Option<Paste> {
    if events && let Some(contents) = snapshot() {
        // The owner already attempted a read, even if it returned no supported formats.
        return (!contents.is_empty()).then_some(Paste::Formats(contents));
    }
    text().map(Paste::Text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_sessions_never_access_the_server_clipboard() {
        let clipboard = Clipboard::new(Scope::SshShare);
        let source = clipboard.source();
        source.clone().bind(8);
        clipboard.focus(1, 8, Some(1), true);
        assert!(source.backend().is_none());
        assert!(source.formats().is_empty());
        assert_eq!(
            ClipboardBackend::write(&source, &[]),
            Err(ClipboardError::Unsupported)
        );
    }

    #[test]
    fn paste_follows_the_focused_view_and_its_current_pane() {
        let clipboard = Clipboard::default();
        clipboard.focus(1, 8, Some(1), true);
        assert!(clipboard.focused(1, 8));
        clipboard.focus(2, 8, Some(2), true);
        assert!(!clipboard.focused(1, 8));
        clipboard.select(2, 9);
        assert!(!clipboard.focused(2, 8));
        assert!(clipboard.focused(2, 9));
        clipboard.detach(2);
        assert!(!clipboard.focused(2, 9));
    }

    #[test]
    fn paste_events_keep_binary_formats_and_never_read_the_clipboard_twice() {
        let no_text = || -> Option<String> { panic!("unexpected second clipboard read") };
        let snapshot = || {
            Some(vec![ClipboardData {
                mime: "image/png",
                bytes: vec![0, 255],
            }])
        };
        let Some(Paste::Formats(formats)) = read_paste(true, snapshot, no_text) else {
            panic!("missing clipboard formats");
        };
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].mime, "image/png");
        assert_eq!(formats[0].bytes, [0, 255]);
        assert!(read_paste(true, || Some(Vec::new()), no_text).is_none());
    }

    #[test]
    fn plain_paste_distinguishes_unavailable_and_empty_text() {
        let no_snapshot = || -> Option<Vec<ClipboardData>> { panic!("paste events disabled") };
        assert!(read_paste(false, no_snapshot, || None).is_none());
        assert!(matches!(
            read_paste(false, no_snapshot, || Some(String::new())),
            Some(Paste::Text(text)) if text.is_empty()
        ));
        assert!(matches!(
            read_paste(true, || None, || Some("日本語\r\n".into())),
            Some(Paste::Text(text)) if text == "日本語\r\n"
        ));
    }
}
