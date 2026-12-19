use crate::TerminalSession;
mod model;
pub use model::*;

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
    /// A host-only operation. PTY bytes and child environment cannot grant access.
    pub fn set_apc_v2_allowed(&self, allowed: bool) -> bool {
        if self.exited() {
            return false;
        }
        self.worker.update(true, move |screen| {
            if allowed {
                let granted = screen.ghostty.enable_apc_v2();
                (granted, granted)
            } else {
                screen.ghostty.disable_apc_v2();
                (true, true)
            }
        })
    }

    pub fn apc_document(&self, id: &str) -> Option<std::sync::Arc<crate::ApcDocument>> {
        let id = InlineTicket::parse(id.as_bytes())?;
        self.worker
            .try_query(move |screen| screen.ghostty.apc_document(id.as_str()))
            .ok()
            .flatten()
    }

    /// Register a host-issued instance for this pane's PTY and control socket.
    pub fn register_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        if self.exited() {
            return false;
        }
        self.worker.update(true, move |screen| {
            let registered = screen.ghostty.register(id);
            (registered, registered)
        })
    }

    /// Mount at an absolute cell of the active screen, even in scrollback or DECOM.
    pub fn mount_webview(
        &self,
        id: &str,
        col: u16,
        row: u16,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<()> {
        self.mount_webview_with(
            id,
            AnchorKind::Active { col, row },
            cols,
            rows,
            SurfaceLayout::default(),
        )?;
        Ok(())
    }

    /// The session owner checks connection ownership and registration-level
    /// input permission before submitting a placement to the grid worker.
    pub fn mount_webview_with(
        &self,
        id: &str,
        anchor: AnchorKind,
        cols: u16,
        rows: u16,
        layout: SurfaceLayout,
    ) -> Result<(), WebviewError> {
        let size = Extent::new(cols, rows).ok_or(WebviewError::SizeOutOfRange)?;
        self.edit_webview(id, move |terminal, id| {
            terminal.mount_with(id, anchor, size, layout)
        })
    }

    pub fn update_webview(&self, id: &str, update: SurfaceUpdate) -> Result<(), WebviewError> {
        self.edit_webview(id, move |terminal, id| terminal.update(id, update))
    }

    fn edit_webview(
        &self,
        id: &str,
        edit: impl FnOnce(&mut crate::ghostty::Terminal, InlineTicket) -> Result<(), WebviewError>
        + Send
        + 'static,
    ) -> Result<(), WebviewError> {
        let id = InlineTicket::parse(id.as_bytes()).ok_or(WebviewError::MalformedInstance)?;
        if self.exited() {
            return Err(WebviewError::OwnerGone);
        }
        self.worker
            .try_update(true, move |screen| {
                let result = edit(&mut screen.ghostty, id);
                let changed = result.is_ok();
                (result, changed)
            })
            .map_err(|_| WebviewError::OwnerGone)?
    }

    /// The published input override for one instance, including hidden placements.
    pub fn webview_interactive(&self, id: &str) -> Option<bool> {
        let id = InlineTicket::parse(id.as_bytes())?;
        self.worker
            .try_query(move |screen| screen.ghostty.interactive(id))
            .ok()
            .flatten()
    }

    /// Consume lifecycle changes and take all published input overrides in
    /// one worker turn, including hidden placements and the held frame.
    pub fn take_webview_state(&self) -> (Vec<WebviewChange>, Vec<(String, bool)>) {
        self.worker
            .query(|screen| screen.ghostty.take_webview_state())
    }

    pub fn unmount_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        self.worker.update(true, move |screen| {
            let changed = screen.ghostty.unmount(Some(id));
            (changed, changed)
        })
    }

    /// Invalidate a registration and release any placement it owns.
    pub fn remove_webview(&self, id: &str) -> bool {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return false;
        };
        self.worker.update(true, move |screen| {
            let changed = screen.ghostty.remove(id);
            (changed, changed)
        })
    }

    /// Candidate placements ordered back to front, before pixel clipping.
    pub fn webview_placements(&self) -> Vec<WebviewPlacement> {
        self.webview_placements_with_overscan(false)
    }

    pub fn webview_placements_with_overscan(
        &self,
        include_preceding: bool,
    ) -> Vec<WebviewPlacement> {
        let display = self.default_frame();
        display
            .frame
            .webviews
            .iter()
            .filter(|view| {
                view.candidate(display.frame.cols, display.frame.rows, include_preceding)
            })
            .cloned()
            .collect()
    }

    pub fn webview_state(&self, id: &str) -> WebviewState {
        let Some(id) = InlineTicket::parse(id.as_bytes()) else {
            return WebviewState::Unregistered;
        };
        self.worker
            .try_query(move |screen| {
                screen
                    .ghostty
                    .state_with_fraction(id, screen.scroll_fraction)
            })
            .unwrap_or(WebviewState::Unregistered)
    }

    /// Consume the changes since the previous call, including hidden placements.
    pub fn take_webview_changes(&self) -> Vec<WebviewChange> {
        self.worker.query(|screen| screen.ghostty.take_changes())
    }
}

#[cfg(any(test, feature = "apc-fuzzing"))]
mod apc_fuzz;
#[cfg(any(test, feature = "apc-fuzzing"))]
mod stream_observation;
#[cfg(feature = "apc-fuzzing")]
pub use apc_fuzz::check_apc_stream;

#[cfg(test)]
mod tests;
