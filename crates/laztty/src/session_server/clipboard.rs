use crate::session_wire::ClipboardWrite;
use laztty_session::PaneId;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Default)]
pub(super) struct Clipboard(Arc<Mutex<Vec<FocusedView>>>);

struct FocusedView {
    id: u64,
    pane: PaneId,
    epoch: u64,
    pending: Option<String>,
}

impl Clipboard {
    pub fn source(&self) -> Source {
        Source {
            clipboard: self.clone(),
            pane: Arc::new(OnceLock::new()),
        }
    }

    pub fn focus(&self, id: u64, pane: PaneId, epoch: Option<u64>) {
        let mut focused = self.0.lock().unwrap();
        focused.retain(|view| view.id != id);
        if let Some(epoch) = epoch {
            // A new foreground view supersedes an undelivered write for this
            // pane, including when two desktops have focused session windows.
            for view in focused.iter_mut().filter(|view| view.pane == pane) {
                view.pending = None;
            }
            focused.push(FocusedView {
                id,
                pane,
                epoch,
                pending: None,
            });
        }
    }

    pub fn detach(&self, id: u64) {
        self.0.lock().unwrap().retain(|view| view.id != id);
    }

    pub fn select(&self, id: u64, pane: PaneId) {
        let mut focused = self.0.lock().unwrap();
        if let Some(view) = focused.iter_mut().find(|view| view.id == id)
            && view.pane != pane
        {
            view.pane = pane;
            view.pending = None;
        }
    }

    pub fn take(&self, id: u64) -> Option<ClipboardWrite> {
        let mut focused = self.0.lock().unwrap();
        let view = focused.iter_mut().find(|view| view.id == id)?;
        Some(ClipboardWrite {
            epoch: view.epoch,
            text: view.pending.take()?,
        })
    }
}

#[derive(Clone)]
pub(super) struct Source {
    clipboard: Clipboard,
    pane: Arc<OnceLock<PaneId>>,
}

impl Source {
    pub fn bind(self, pane: PaneId) {
        self.pane.set(pane).expect("new clipboard source");
    }

    pub fn write(&self, text: String) {
        let Some(&pane) = self.pane.get() else { return };
        let mut focused = self.clipboard.0.lock().unwrap();
        if let Some(view) = focused.iter_mut().rev().find(|view| view.pane == pane) {
            view.pending = Some(text);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_follow_the_emitting_pane_and_do_not_survive_detach() {
        let clipboard = Clipboard::default();
        let first = clipboard.source();
        first.clone().bind(3);
        let other = clipboard.source();
        other.clone().bind(4);

        first.write("detached".into());
        clipboard.focus(11, 3, Some(1));
        assert!(clipboard.take(11).is_none());

        clipboard.focus(12, 4, Some(1));
        first.write("one".into());
        other.write("different pane".into());
        clipboard.focus(13, 3, Some(2));
        assert!(clipboard.take(11).is_none());
        assert!(clipboard.take(13).is_none());
        assert_eq!(clipboard.take(12).unwrap().text, "different pane");

        first.write(String::new());
        let clear = clipboard.take(13).unwrap();
        assert_eq!(clear.epoch, 2);
        assert!(clear.text.is_empty());
        assert!(clipboard.take(13).is_none());
        assert!(clipboard.take(11).is_none());

        first.write("stale".into());
        clipboard.detach(13);
        clipboard.detach(11);
        clipboard.focus(21, 3, Some(1));
        assert!(clipboard.take(21).is_none());
        first.write("old pane".into());
        clipboard.select(21, 4);
        assert!(clipboard.take(21).is_none());
        first.write("background pane".into());
        assert!(clipboard.take(21).is_none());
        other.write("foreground pane".into());
        assert_eq!(clipboard.take(21).unwrap().text, "foreground pane");
    }
}
