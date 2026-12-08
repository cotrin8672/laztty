use crate::TerminalSession;

/// An inline placement relative to the current viewport of its terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InlineAnchor {
    Pending,
    Hidden,
    Retired,
    Positioned { row: i32, col: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct InlineTicket([u8; 32]);

impl InlineTicket {
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: [u8; 32] = bytes.try_into().ok()?;
        bytes
            .iter()
            .all(|&byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            .then_some(Self(bytes))
    }

    pub(crate) fn parse_osc(bytes: &[u8]) -> Option<Self> {
        Self::parse(bytes.strip_prefix(b"633;P;LazttyInline=")?)
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated hex instance")
    }
}

impl TerminalSession {
    /// Arm a one-shot marker for this terminal's PTY stream.
    pub fn register_inline_anchor(&self, ticket: &str) -> bool {
        let Some(ticket) = InlineTicket::parse(ticket.as_bytes()) else {
            return false;
        };
        !self.exited()
            && self
                .shared
                .screen
                .lock()
                .unwrap()
                .ghostty
                .register_inline(ticket)
    }

    /// Return the placement's signed row, including rows outside the viewport.
    pub fn inline_anchor(&self, ticket: &str) -> InlineAnchor {
        let Some(ticket) = InlineTicket::parse(ticket.as_bytes()) else {
            return InlineAnchor::Retired;
        };
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .inline_anchor(ticket)
    }

    /// Invalidate a pending marker or remove a placement.
    pub fn remove_inline_anchor(&self, ticket: &str) {
        if let Some(ticket) = InlineTicket::parse(ticket.as_bytes()) {
            self.shared
                .screen
                .lock()
                .unwrap()
                .ghostty
                .remove_inline(ticket);
        }
    }
}
