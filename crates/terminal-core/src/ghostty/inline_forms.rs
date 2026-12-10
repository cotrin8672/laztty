#![forbid(unsafe_code)]

use super::{GridSpace, MAX_APC_BYTES, Pin, Terminal};
use crate::{InlineAnchor, inline_anchors::InlineTicket};

#[derive(Default)]
pub(super) struct InlineAnchors {
    ticket: Option<(InlineTicket, TicketState)>,
    pub(super) awaiting_st: Option<InlineTicket>,
}

enum TicketState {
    Pending,
    Placed(FormPin),
    Retired,
}

struct FormPin {
    pin: Pin,
    trailing_cells: u16,
}

impl Terminal {
    pub(crate) fn register_inline(&mut self, ticket: InlineTicket) -> bool {
        if self.inline_forms.ticket.is_some()
            || (self.registrations.is_empty() && !self.native.set_apc_limit(MAX_APC_BYTES))
        {
            return false;
        }
        self.inline_forms.ticket = Some((ticket, TicketState::Pending));
        true
    }

    pub(super) fn inline_pending(&self) -> bool {
        matches!(self.inline_forms.ticket, Some((_, TicketState::Pending)))
    }

    pub(super) fn inline_end(&mut self, ticket: InlineTicket, needs_st: bool) {
        if needs_st {
            self.inline_forms.awaiting_st = Some(ticket);
        } else {
            self.bind_inline(ticket);
        }
    }

    pub(super) fn bind_inline(&mut self, ticket: InlineTicket) {
        if !matches!(self.inline_forms.ticket, Some((current, TicketState::Pending)) if current == ticket)
        {
            return;
        }
        let state = if self.native.alternate() {
            TicketState::Retired
        } else {
            // OSC does not print. A pending wrap still belongs to the last
            // cell until the next printable character advances the cursor.
            let (col, row) = self.native.cursor_position();
            let reference = self.inline_reference_col(col, row.into());
            self.pin_at(GridSpace::Active, reference, row.into())
                .map_or(TicketState::Retired, |pin| {
                    TicketState::Placed(FormPin {
                        pin,
                        trailing_cells: col - reference,
                    })
                })
        };
        self.inline_forms.ticket = Some((ticket, state));
        if self.registrations.is_empty() {
            self.native.set_apc_limit(0);
        }
    }

    fn inline_reference_col(&self, col: u16, row: u32) -> u16 {
        if col == 0 || self.native.row_wrap(self.native.history_rows() + row) {
            return col;
        }
        let cell_at = |x| {
            self.native
                .grid_ref(GridSpace::Active, x, row)
                .and_then(|cell| cell.packed_cell())
        };
        if !(col..self.native.cols()).all(|x| cell_at(x).is_some_and(|cell| cell.is_empty())) {
            return col;
        }
        // Ghostty clamps pins in trailing blank cells to the new line width.
        // Keep their distance from the last cell that reflows with the text.
        (0..col)
            .rev()
            .find(|&x| cell_at(x).is_some_and(|cell| !cell.is_empty()))
            .unwrap_or(0)
    }

    pub(crate) fn inline_anchor_for_frame(&self) -> Option<InlineAnchor> {
        self.inline_forms
            .ticket
            .as_ref()
            .map(|(_, state)| match state {
                TicketState::Pending => InlineAnchor::Pending,
                TicketState::Placed(pin) => self.project_inline(pin),
                TicketState::Retired => InlineAnchor::Retired,
            })
    }

    fn project_inline(&self, anchor: &FormPin) -> InlineAnchor {
        if !anchor.pin.has_value() {
            return InlineAnchor::Retired;
        }
        if self.native.alternate() {
            return InlineAnchor::Hidden;
        }
        let Some(point) = anchor.pin.point(GridSpace::Screen) else {
            return InlineAnchor::Retired;
        };
        let width = u32::from(self.native.cols());
        let col = u32::from(point.x) + u32::from(anchor.trailing_cells);
        InlineAnchor::Positioned {
            row: (i64::from(point.y) + i64::from(col / width)
                - self.native.scrollbar().offset as i64) as i32,
            col: (col % width) as u16,
        }
    }

    pub(crate) fn inline_anchor(&self, ticket: InlineTicket) -> InlineAnchor {
        if !matches!(self.inline_forms.ticket, Some((current, _)) if current == ticket) {
            return InlineAnchor::Retired;
        }
        if let Some(held) = &self.hold {
            return held
                .frame
                .as_ref()
                .and_then(|frame| frame.inline_anchor)
                .unwrap_or(InlineAnchor::Pending);
        }
        self.inline_anchor_for_frame()
            .unwrap_or(InlineAnchor::Retired)
    }

    pub(crate) fn remove_inline(&mut self, ticket: InlineTicket) {
        if !matches!(self.inline_forms.ticket, Some((current, _)) if current == ticket) {
            return;
        }
        let was_pending = self.inline_pending();
        self.inline_forms = InlineAnchors::default();
        if let Some(frame) = self.hold.as_mut().and_then(|held| held.frame.as_mut()) {
            frame.inline_anchor = None;
        }
        if was_pending && self.registrations.is_empty() {
            self.native.set_apc_limit(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scroll, Size, WebviewState};

    const TICKET: &[u8] = b"0123456789abcdef0123456789abcdef";
    const MARKER: &[u8] = b"\x1b]633;P;LazttyInline=0123456789abcdef0123456789abcdef\x1b\\";

    fn ticket() -> InlineTicket {
        InlineTicket::parse(TICKET).unwrap()
    }

    fn terminal(columns: u16, rows: u16) -> Terminal {
        let mut terminal = Terminal::new(Size::new(columns, rows).unwrap()).unwrap();
        assert!(terminal.register_inline(ticket()));
        terminal
    }

    #[test]
    fn a_fragmented_marker_uses_the_cursor_at_its_output_boundary() {
        let output = [b"before\r\n".as_slice(), MARKER, b"\r\n\r\nlater"].concat();
        for chunk_size in [1, 7, output.len()] {
            let mut terminal = terminal(12, 4);
            let interrupted = &MARKER[..MARKER.len() - 2];
            terminal.write(&[interrupted, b"\x18", interrupted, b"\x1b[0m"].concat());
            assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Pending);

            for chunk in output.chunks(chunk_size) {
                terminal.write(chunk);
            }
            assert_eq!(
                terminal.inline_anchor(ticket()),
                InlineAnchor::Positioned { row: 1, col: 0 }
            );
            assert_eq!(terminal.native.cursor_position(), (5, 3));
            assert!(
                terminal
                    .native
                    .text_cell(0, 1, false)
                    .unwrap()
                    .text
                    .is_empty()
            );

            terminal.write(MARKER);
            assert_eq!(
                terminal.inline_anchor(ticket()),
                InlineAnchor::Positioned { row: 1, col: 0 }
            );
        }
    }

    #[test]
    fn bel_terminated_marker_preserves_pending_wrap() {
        let mut terminal = terminal(6, 4);
        let output = [b"abcdef".as_slice(), &MARKER[..MARKER.len() - 2], b"\x07g"].concat();
        terminal.write(&output);
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 0, col: 5 }
        );
        assert_eq!(terminal.native.cursor_position(), (1, 1));
    }

    #[test]
    fn anchor_follows_history_and_retires_when_its_line_is_evicted() {
        let mut terminal = terminal(12, 4);
        terminal.write(b"before\r\n");
        terminal.write(MARKER);
        terminal.write(b"\r\n\r\nlater\r\nlast\r\nend");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: -1, col: 0 }
        );

        terminal.scroll(Scroll::Delta(1));
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 0, col: 0 }
        );
        terminal.write(b"\r\ncontinued");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 0, col: 0 }
        );

        terminal.write(&b"\r\nmore".repeat(super::super::HISTORY_LINES + 1000));
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Retired);
        terminal.write(MARKER);
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Retired);
    }

    #[test]
    fn clearing_history_retires_its_old_anchor() {
        let mut terminal = terminal(12, 2);
        terminal.write(MARKER);
        terminal.write(b"\r\nactive\r\nline");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: -1, col: 0 }
        );
        terminal.write(b"\x1b[3J\r\nnext\r\nlast");
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Retired);
    }

    #[test]
    fn anchor_reflows_while_the_primary_grid_is_inactive() {
        let mut terminal = terminal(6, 5);
        terminal.write(b"abcdefgh");
        terminal.write(MARKER);
        terminal.write(b"\r\nend");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 1, col: 2 }
        );

        terminal.write(b"\x1b[?1049halt");
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Hidden);
        terminal.resize(Size::new(9, 5).unwrap()).unwrap();
        terminal.write(b"\x1b[?1049l");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 0, col: 8 }
        );
        assert!(
            terminal
                .native
                .text_cell(8, 0, false)
                .unwrap()
                .text
                .is_empty()
        );

        terminal.resize(Size::new(4, 5).unwrap()).unwrap();
        terminal.scroll(Scroll::Top);
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 2, col: 0 }
        );
    }

    #[test]
    fn marker_binds_after_cursor_changes_in_synchronized_output() {
        let mut terminal = terminal(12, 3);
        terminal.write(b"\x1b[?2026hbefore\r\n");
        terminal.observe_hold(None);
        terminal.write(MARKER);
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Pending);
        terminal.write(b"\r\nnext\x1b[?2026l");
        terminal.observe_hold(None);
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 1, col: 0 }
        );
        assert_eq!(terminal.native.cursor_position(), (4, 2));
    }

    #[test]
    fn removal_while_alternate_drops_the_pin_and_new_alternate_marker_is_retired() {
        let mut terminal = terminal(12, 3);
        terminal.write(MARKER);
        terminal.write(b"\x1b[?1049h");
        terminal.remove_inline(ticket());
        assert_eq!(terminal.inline_anchor_for_frame(), None);
        assert!(terminal.register_inline(ticket()));
        terminal.write(MARKER);
        terminal.write(b"\x1b[?1049l");
        assert_eq!(terminal.inline_anchor(ticket()), InlineAnchor::Retired);
        assert!(
            terminal
                .native
                .text_cell(0, 0, false)
                .unwrap()
                .text
                .is_empty()
        );
    }

    #[test]
    fn removing_one_kind_of_registration_keeps_the_other_marker_armed() {
        let mut terminal = terminal(12, 3);
        let instance = InlineTicket::parse(b"11111111111111111111111111111111").unwrap();
        assert!(terminal.register(instance));
        terminal.write(&MARKER[..MARKER.len() - 1]);
        assert!(terminal.remove(instance));
        terminal.write(b"\\");
        assert_eq!(
            terminal.inline_anchor(ticket()),
            InlineAnchor::Positioned { row: 0, col: 0 }
        );

        terminal.remove_inline(ticket());
        assert!(terminal.register_inline(ticket()));
        assert!(terminal.register(instance));
        terminal.remove_inline(ticket());
        terminal.write(b"\x1b_Omount;n=11111111111111111111111111111111,r=2,c=4\x1b\\");
        assert_eq!(terminal.state(instance), WebviewState::Visible);
    }
}
