use crate::session_wire::{
    ClipboardReadPrompt, ClipboardWrite, LEGACY_CLIPBOARD_BYTES, clipboard_part,
};
use laztty_core::ClipboardReadRequest;
use laztty_core::lock_or_recover;
use laztty_session::PaneId;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Default)]
pub(super) struct Clipboard(
    Arc<Mutex<State>>,
    Option<Arc<crate::clipboard::ClipboardOwner>>,
);

mod rich;

#[derive(Default)]
struct State {
    focused: Vec<FocusedView>,
    /// Undecided OSC 52 queries, at most one per view. Dropping one releases
    /// the pane's query without a reply.
    reads: Vec<Read>,
    serial: u64,
}

struct FocusedView {
    id: u64,
    pane: PaneId,
    epoch: u64,
    transfer: bool,
    pending: Option<Pending>,
}

struct Pending {
    serial: u64,
    text: String,
    offset: usize,
}

struct Read {
    id: u64,
    view: u64,
    pane: PaneId,
    request: ClipboardReadRequest,
    offered: bool,
}

impl Clipboard {
    pub fn source(&self) -> Source {
        Source {
            clipboard: self.clone(),
            pane: Arc::new(OnceLock::new()),
        }
    }

    pub fn focus(&self, id: u64, pane: PaneId, epoch: Option<u64>, transfer: bool) {
        let mut state = lock_or_recover(&self.0);
        state.focused.retain(|view| view.id != id);
        if let Some(epoch) = epoch {
            // A new foreground view supersedes an undelivered write for this
            // pane, including when two desktops have focused session windows.
            for view in state.focused.iter_mut().filter(|view| view.pane == pane) {
                view.pending = None;
            }
            state.focused.push(FocusedView {
                id,
                pane,
                epoch,
                transfer,
                pending: None,
            });
        }
        // A read stays with the view that was asked. Its prompt may take the
        // keyboard focus while the user decides.
    }

    pub fn detach(&self, id: u64) {
        let mut state = lock_or_recover(&self.0);
        state.focused.retain(|view| view.id != id);
        state.reads.retain(|read| read.view != id);
    }

    pub fn select(&self, id: u64, pane: PaneId) {
        let mut state = lock_or_recover(&self.0);
        if let Some(view) = state.focused.iter_mut().find(|view| view.id == id)
            && view.pane != pane
        {
            view.pane = pane;
            view.pending = None;
        }
        state
            .reads
            .retain(|read| read.view != id || read.pane == pane);
    }

    /// The next write for this view: a whole text or the next part of it.
    pub fn take(&self, id: u64) -> Option<ClipboardWrite> {
        let mut state = lock_or_recover(&self.0);
        let view = state.focused.iter_mut().find(|view| view.id == id)?;
        let pending = view.pending.as_mut()?;
        if !view.transfer {
            let pending = view.pending.take()?;
            return (pending.text.len() <= LEGACY_CLIPBOARD_BYTES).then_some(ClipboardWrite {
                epoch: view.epoch,
                text: pending.text,
                part: None,
            });
        }
        let (part, text) = clipboard_part(pending.serial, &pending.text, pending.offset);
        let write = ClipboardWrite {
            epoch: view.epoch,
            text: text.to_owned(),
            part,
        };
        pending.offset += text.len();
        if pending.offset == pending.text.len() {
            view.pending = None;
        }
        Some(write)
    }

    pub fn has_pending(&self, id: u64) -> bool {
        let state = lock_or_recover(&self.0);
        let has_write = state.focused.iter().any(|view| {
            view.id == id
                && view.pending.as_ref().is_some_and(|pending| {
                    view.transfer || pending.text.len() <= LEGACY_CLIPBOARD_BYTES
                })
        });
        let has_read = state
            .reads
            .iter()
            .any(|read| read.view == id && !read.offered);
        has_write || has_read
    }

    /// A query not yet offered to this view.
    pub fn offer_read(&self, id: u64) -> Option<ClipboardReadPrompt> {
        let mut state = lock_or_recover(&self.0);
        let read = state
            .reads
            .iter_mut()
            .find(|read| read.view == id && !read.offered)?;
        read.offered = true;
        Some(ClipboardReadPrompt {
            id: read.id,
            pane: read.pane,
        })
    }

    /// Only the view that was offered the query can answer it, and only while
    /// it still shows the querying pane. Anything else releases nothing here.
    pub fn answer_read(&self, id: u64, request: u64, text: Option<String>) {
        let mut state = lock_or_recover(&self.0);
        let Some(index) = state
            .reads
            .iter()
            .position(|read| read.view == id && read.offered && read.id == request)
        else {
            return;
        };
        let read = state.reads.swap_remove(index);
        drop(state);
        if let Some(text) = text {
            read.request.answer(text);
        }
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
        let mut state = lock_or_recover(&self.clipboard.0);
        state.serial += 1;
        let serial = state.serial;
        if let Some(view) = state
            .focused
            .iter_mut()
            .rev()
            .find(|view| view.pane == pane)
        {
            // A later write replaces an earlier one, even when some of its
            // parts have been sent. The window discards the incomplete text.
            view.pending = Some(Pending {
                serial,
                text,
                offset: 0,
            });
        }
    }

    /// Route a query to the window focused on this pane. Without one, or for
    /// a v1 window that cannot answer, the request is released here.
    pub fn read(&self, request: ClipboardReadRequest) {
        let Some(&pane) = self.pane.get() else { return };
        let mut state = lock_or_recover(&self.clipboard.0);
        let Some(view) = state
            .focused
            .iter()
            .rev()
            .find(|view| view.pane == pane)
            .filter(|view| view.transfer)
            .map(|view| view.id)
        else {
            return;
        };
        let previous = state.reads.iter().position(|read| read.view == view);
        state.serial += 1;
        let read = Read {
            id: state.serial,
            view,
            pane,
            request,
            offered: false,
        };
        match previous {
            Some(index) => state.reads[index] = read,
            None => state.reads.push(read),
        }
    }
}

#[cfg(test)]
mod tests;
