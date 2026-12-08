use crate::{TerminalSession, inline_anchors::InlineTicket};
use anyhow::{Context, Result};

/// A WebView's top-left cell and requested size in the pane's current viewport.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WebviewPlacement {
    pub id: String,
    pub col: u16,
    /// May be negative when the top of the rectangle is above the viewport.
    pub row: i32,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebviewState {
    Unregistered,
    Unplaced,
    Hidden,
    Visible,
}

/// Lifecycle events in the order they were applied to the pane's grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebviewChange {
    Mounted {
        instance: String,
        rows: u16,
        cols: u16,
    },
    Unmounted {
        instance: Option<String>,
    },
    Evicted {
        instances: Vec<String>,
    },
}

pub(crate) const MAX_APC_BYTES: usize = 1024;

#[derive(Clone, Copy)]
pub(crate) struct Extent {
    pub cols: u16,
    pub rows: u16,
}

impl Extent {
    pub(crate) fn new(cols: u16, rows: u16) -> Option<Self> {
        ((1..=400).contains(&cols) && (1..=200).contains(&rows)).then_some(Self { cols, rows })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Mount(InlineTicket, Extent),
    Unmount(Option<InlineTicket>),
}

impl Command {
    /// Parse APC payloads owned by the Orzma protocol.
    pub(crate) fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > MAX_APC_BYTES {
            return None;
        }
        let mut parts = payload.splitn(2, |&byte| byte == b';');
        let verb = parts.next()?;
        let Some(parameters) = parts.next() else {
            return (verb == b"Ounmount").then_some(Self::Unmount(None));
        };
        if verb == b"Ounmount" {
            let id = InlineTicket::parse(parameters.strip_prefix(b"n=")?)?;
            return Some(Self::Unmount(Some(id)));
        }
        if verb != b"Omount" {
            return None;
        }

        let (mut id, mut rows, mut cols) = (None, None, None);
        for field in parameters.split(|&byte| byte == b',') {
            match field {
                [b'n', b'=', value @ ..] if id.is_none() => id = Some(InlineTicket::parse(value)?),
                [b'r', b'=', value @ ..] if rows.is_none() => rows = Some(decimal(value)?),
                [b'c', b'=', value @ ..] if cols.is_none() => cols = Some(decimal(value)?),
                _ => return None,
            }
        }
        Some(Self::Mount(id?, Extent::new(cols?, rows?)?))
    }
}

fn decimal(value: &[u8]) -> Option<u16> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

impl TerminalSession {
    /// Register a host-issued instance for this pane's PTY and control socket.
    pub fn register_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        if self.exited() {
            return false;
        }
        let registered = self.shared.screen.lock().unwrap().ghostty.register(id);
        if registered {
            self.shared.dirty();
        }
        registered
    }

    /// Mount at an absolute cell of the active screen, even in scrollback or DECOM.
    pub fn mount_webview(&self, id: &str, col: u16, row: u16, cols: u16, rows: u16) -> Result<()> {
        let id = InlineTicket::parse(id.as_bytes()).context("invalid WebView instance")?;
        let size = Extent::new(cols, rows).context("invalid WebView rectangle size")?;
        anyhow::ensure!(!self.exited(), "terminal closed");
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .mount(id, col, row, size)?;
        self.shared.dirty();
        Ok(())
    }

    pub fn unmount_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        let unmounted = self.shared.screen.lock().unwrap().ghostty.unmount(Some(id));
        if unmounted {
            self.shared.dirty();
        }
        unmounted
    }

    /// Invalidate a registration and release any placement it owns.
    pub fn remove_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        let removed = self.shared.screen.lock().unwrap().ghostty.remove(id);
        if removed {
            self.shared.dirty();
        }
        removed
    }

    /// Visible placements ordered back to front for drawing and hit testing.
    pub fn webview_placements(&self) -> Vec<WebviewPlacement> {
        self.webview_placements_with_overscan(false)
    }

    pub fn webview_placements_with_overscan(
        &self,
        include_preceding: bool,
    ) -> Vec<WebviewPlacement> {
        let screen = self.shared.screen.lock().unwrap();
        let preceding = include_preceding
            && screen.scroll_fraction > 0.0
            && screen.ghostty.scroll_offset() < screen.ghostty.max_scroll_offset();
        if preceding {
            screen.ghostty.placements_with_overscan(true)
        } else {
            screen.ghostty.placements()
        }
    }

    pub fn webview_state(&self, id: &str) -> WebviewState {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return WebviewState::Unregistered;
        };
        self.shared.screen.lock().unwrap().ghostty.state(id)
    }

    /// Consume the changes since the previous call, including hidden placements.
    pub fn take_webview_changes(&self) -> Vec<WebviewChange> {
        self.shared.screen.lock().unwrap().ghostty.take_changes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orzma_apc_conformance() {
        let corpus: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/orzma-apc.json")).unwrap();
        for case in corpus.as_array().unwrap() {
            let payload = case["payload"].as_str().unwrap();
            let actual = match Command::parse(payload.as_bytes()) {
                Some(Command::Mount(..)) => "mount",
                Some(Command::Unmount(Some(_))) => "unmount",
                Some(Command::Unmount(None)) => "unmount_all",
                None => "ignore",
            };
            assert_eq!(actual, case["expected"].as_str().unwrap(), "{payload:?}");
        }
    }
}
