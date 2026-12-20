//! Host-configured Orzma v2 display. Child output cannot enable this state.
use super::{NativeEvent, Terminal};
use crate::{
    AnchorKind, InlineTicket, RelativeTo, SurfaceLayout, WebviewError,
    orzma_v2::{
        Document, Grid, State,
        wire::{Anchor, Code, Placement},
    },
    webview_placement::{Extent, MAX_APC_BYTES},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub(super) struct OfflineApc {
    namespace: u64,
    state: State,
}

pub(super) struct Projection<'a> {
    terminal: &'a mut Terminal,
    namespace: u64,
}

impl Terminal {
    pub(crate) fn enable_apc_v2(&mut self) -> bool {
        if self.apc_v2.is_some() {
            return true;
        }
        if !self.native.set_apc_limit(crate::orzma_v2::wire::MAX_APC) {
            return false;
        }
        static NAMESPACE: AtomicU64 = AtomicU64::new(1);
        let namespace = NAMESPACE.fetch_add(1, Ordering::Relaxed);
        self.apc_v2 = Some(OfflineApc {
            namespace,
            state: State::default(),
        });
        true
    }

    pub(crate) fn disable_apc_v2(&mut self) {
        if self.apc_v2.take().is_none() {
            return;
        }
        let retiring = self.apc_tickets.drain().collect::<Vec<_>>();
        self.retire_apc_anchors(&retiring);
        self.awaiting_v2 = None;
        self.apc_payload_len = None;
        // EOF retires the v2 routes without draining earlier PTY events out of order.
        self.native.set_apc_limit(if self.registrations.is_empty() {
            0
        } else {
            MAX_APC_BYTES
        });
    }

    pub(crate) fn apc_transfer_deadline(&self) -> Option<Instant> {
        self.apc_v2.as_ref()?.state.transfer_deadline()
    }

    pub(crate) fn expire_apc_transfer(&mut self, now: Instant) {
        if let Some(apc) = self.apc_v2.as_mut() {
            apc.state.expire_transfer(now);
        }
    }

    pub(crate) fn apc_document(&self, ticket: &str) -> Option<Arc<Document>> {
        let apc = self.apc_v2.as_ref()?;
        let ticket_id = InlineTicket::parse(ticket.as_bytes())?;
        let key = parse_ticket(&ticket_id, apc.namespace)?;
        self.apc_tickets
            .contains(&ticket_id)
            .then(|| apc.state.document(key))
            .flatten()
    }

    pub(super) fn dispatch_v2(&mut self, data: Vec<u8>) {
        let Some(mut apc) = self.apc_v2.take() else {
            return;
        };
        let namespace = apc.namespace;
        let mut grid = Projection {
            terminal: self,
            namespace,
        };
        let before = grid.terminal.native.alternate();
        if let Some(reply) = apc.state.dispatch(&mut grid, &data, Instant::now()) {
            grid.terminal
                .apc_events
                .extend(grid.terminal.native.take_events());
            grid.terminal.apc_events.push(NativeEvent::PtyWrite(reply));
        }
        if grid.terminal.native.alternate() != before {
            apc.state.cancel_transfer();
        }
        self.apc_v2 = Some(apc);
    }

    pub(super) fn collect_apc_vt_events(&mut self) -> bool {
        if self.apc_v2.is_none() {
            return false;
        }
        let events = self.native.take_events();
        let reset = events
            .iter()
            .any(|event| matches!(event, NativeEvent::Reset));
        self.apc_events.extend(events);
        reset
    }

    /// Reconcile anchor evictions, and abort unfinished uploads when the
    /// screen changes or VT is reset; a stale continuation never crosses it.
    pub(crate) fn update_apc_anchors(&mut self, reset: bool) {
        let Some(apc) = self.apc_v2.as_mut() else {
            return;
        };
        if reset {
            apc.state.cancel_transfer();
        }
        let namespace = apc.namespace;
        self.apc_tickets.retain(|ticket| {
            let keep = self.anchors.iter().any(|anchor| anchor.id == *ticket);
            if !keep && let Some(key) = parse_ticket(ticket, namespace) {
                apc.state.forget_placement(key);
            }
            keep
        });
    }
}

fn ticket(namespace: u64, key: u64) -> InlineTicket {
    InlineTicket::parse(format!("{namespace:016x}{key:016x}").as_bytes()).expect("32 lowercase hex")
}

fn parse_ticket(id: &InlineTicket, namespace: u64) -> Option<u64> {
    let (prefix, suffix) = id.as_str().split_at(16);
    (u64::from_str_radix(prefix, 16).ok()? == namespace)
        .then(|| u64::from_str_radix(suffix, 16).ok())
        .flatten()
}

impl Grid for Projection<'_> {
    fn place(&mut self, key: u64, placement: Placement, parent: Option<u64>) -> Result<(), Code> {
        let id = ticket(self.namespace, key);
        if self.terminal.registrations.contains(&id) {
            return Err(Code::Busy);
        }
        if self.terminal.relocates_apc_parent(id) {
            return Err(Code::Invalid);
        }
        let (col, row) = self.terminal.native.cursor_position();
        let anchor = match placement.anchor {
            Anchor::Cursor { .. } => AnchorKind::Active { col, row },
            Anchor::Viewport => AnchorKind::Viewport { col, row },
            Anchor::Relative { x, y, .. } => AnchorKind::Relative(RelativeTo {
                parent: ticket(self.namespace, parent.ok_or(Code::NotFound)?),
                row: y,
                col: x,
            }),
        };
        let size = Extent::new(placement.cols, placement.rows).ok_or(Code::Invalid)?;
        let fresh = self.terminal.apc_tickets.insert(id);
        let result = self.terminal.mount_with(
            id,
            anchor,
            size,
            SurfaceLayout {
                zindex: placement.z,
                offset: placement.offset,
                interactive: Some(true),
            },
        );
        if let Err(error) = result {
            if fresh {
                self.terminal.apc_tickets.remove(&id);
            }
            return Err(match error {
                WebviewError::PlacementLimit => Code::Full,
                WebviewError::UnknownParent | WebviewError::UnknownInstance => Code::NotFound,
                _ => Code::Invalid,
            });
        }
        if matches!(placement.anchor, Anchor::Cursor { advance: true }) {
            let movement = format!("\x1b[{}C\x1b[{}B", size.cols, size.rows);
            self.terminal.vt_write(movement.as_bytes());
        }
        Ok(())
    }

    fn visible(&self, key: u64) -> bool {
        let id = ticket(self.namespace, key);
        self.terminal
            .placements_with_overscan(false)
            .iter()
            .any(|placement| {
                placement.id == id.as_str()
                    && placement.intersects(
                        self.terminal.native.grid_size(),
                        self.terminal.cell_size,
                        0.0,
                    )
            })
    }

    fn remove(&mut self, key: u64) {
        let id = ticket(self.namespace, key);
        self.terminal.apc_tickets.remove(&id);
        self.terminal.retire_apc_anchors(&[id]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    fn pty_replies(terminal: &mut Terminal) -> Vec<Vec<u8>> {
        terminal
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                NativeEvent::PtyWrite(value) => Some(value),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn normal_pty_path_is_default_off_and_legacy_does_not_remove_apc() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        let widget = b"\x1b_Oa=T,i=8,p=3,r=1,c=2,C=1;b2xk\x1b\\";
        terminal.write(widget);
        assert!(pty_replies(&mut terminal).is_empty());
        assert!(terminal.placements().is_empty());

        assert!(terminal.enable_apc_v2());
        // The final ST byte must be the last thing needed for publication.
        terminal.write(&widget[..widget.len() - 1]);
        assert!(terminal.placements().is_empty());
        assert!(pty_replies(&mut terminal).is_empty());
        terminal.write(&widget[widget.len() - 1..]);
        assert_eq!(
            pty_replies(&mut terminal),
            [b"\x1b_Oi=8,p=3;OK\x1b\\".to_vec()]
        );
        let id = terminal.placements().pop().unwrap().id;
        assert_eq!(terminal.apc_document(&id).unwrap().text(), "old");

        let legacy = InlineTicket::parse(b"0123456789abcdef0123456789abcdef").unwrap();
        assert!(terminal.register(legacy));
        terminal.write(b"\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=1,c=1\x1b\\");
        assert_eq!(terminal.placements().len(), 2);
        terminal.write(b"\x1b_Ounmount\x1b\\");
        assert_eq!(terminal.placements().len(), 1);
        assert!(terminal.apc_document(&id).is_some());
        terminal.write(b"\x1b_Oa=d,d=I,i=8\x1b\\");
        assert_eq!(pty_replies(&mut terminal), [b"\x1b_Oi=8;OK\x1b\\".to_vec()]);
        assert!(terminal.apc_document(&id).is_none());
        assert!(terminal.placements().is_empty());
    }

    #[test]
    fn successful_cursor_placements_advance_but_unsupported_events_do_not() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        assert!(terminal.enable_apc_v2());
        terminal.write(b"\x1b[2;4H\x1b_Oa=T,i=5,c=4,r=2;b2xk\x1b\\");
        assert_eq!(terminal.native.cursor_position(), (7, 3));
        assert_eq!(pty_replies(&mut terminal), [b"\x1b_Oi=5;OK\x1b\\".to_vec()]);
        terminal.write(b"\x1b_Oa=e,i=5;cGF5bG9hZA==\x1b\\");
        assert_eq!(terminal.native.cursor_position(), (7, 3));
        assert_eq!(
            pty_replies(&mut terminal),
            [b"\x1b_Oi=5;ENOTSUP\x1b\\".to_vec()]
        );
        assert_eq!(terminal.placements().len(), 1);
    }

    #[test]
    fn split_registration_does_not_survive_screen_transition() {
        let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
        assert!(terminal.enable_apc_v2());
        terminal.write(b"\x1b_Oa=T,i=5,c=2,r=1,m=1;PGI+\x1b\\\x1b[?1049h");
        terminal.write(b"\x1b_Om=0;eDwvYj4=\x1b\\");
        assert!(terminal.placements().is_empty());
        assert!(pty_replies(&mut terminal).is_empty());
    }

    fn send_apc(terminal: &mut Terminal, request: &[u8], expected: &[u8]) {
        terminal.write(request);
        assert_eq!(pty_replies(terminal), [expected.to_vec()]);
    }

    fn projected_parent_and_child(terminal: &mut Terminal) {
        assert!(terminal.enable_apc_v2());
        send_apc(
            terminal,
            b"\x1b[2;4H\x1b_Oa=T,i=8,p=3,r=1,c=2,C=1;b2xk\x1b\\",
            b"\x1b_Oi=8,p=3;OK\x1b\\",
        );
        send_apc(
            terminal,
            b"\x1b_Oa=T,i=9,p=4,r=1,c=2,P=8,Q=3,H=2,V=1;Y2hpbGQ=\x1b\\",
            b"\x1b_Oi=9,p=4;OK\x1b\\",
        );
    }

    #[test]
    fn moving_named_parent_keeps_child_and_rejects_move_across_screens() {
        let mut terminal = Terminal::new(Size::new(30, 10).unwrap()).unwrap();
        projected_parent_and_child(&mut terminal);
        let initial = terminal.placements();
        assert_eq!(initial.len(), 2);
        send_apc(
            &mut terminal,
            b"\x1b[4;8H\x1b_Oa=p,i=8,p=3,r=2,c=4,C=1\x1b\\",
            b"\x1b_Oi=8,p=3;OK\x1b\\",
        );
        let moved = terminal.placements();
        assert_eq!(moved.len(), 2);
        for before in initial {
            let after = moved
                .iter()
                .find(|position| position.id == before.id)
                .unwrap();
            assert_eq!((after.row, after.col), (before.row + 2, before.col + 4));
        }
        terminal.write(b"\x1b[?1049h");
        send_apc(
            &mut terminal,
            b"\x1b_Oa=p,i=8,p=3,r=1,c=1,C=1\x1b\\",
            b"\x1b_Oi=8,p=3;EINVAL\x1b\\",
        );
        assert!(terminal.placements().is_empty());
        terminal.write(b"\x1b[?1049l");
        assert_eq!(terminal.placements(), moved);
        send_apc(
            &mut terminal,
            b"\x1b_Oa=d,d=i,i=8,p=3\x1b\\",
            b"\x1b_Oi=8,p=3;OK\x1b\\",
        );
        assert!(terminal.placements().is_empty());
        assert!(
            moved
                .iter()
                .all(|position| terminal.apc_document(&position.id).is_none())
        );
    }

    #[test]
    fn retransmitting_document_retires_all_of_its_old_placement_family() {
        let mut terminal = Terminal::new(Size::new(30, 10).unwrap()).unwrap();
        projected_parent_and_child(&mut terminal);
        let original = terminal.placements();
        // The new document would delete its proposed parent. Keep both old
        // placements and their original content on this failed replacement.
        send_apc(
            &mut terminal,
            b"\x1b_Oa=T,i=8,p=5,r=1,c=1,P=8,Q=3;bmV3\x1b\\",
            b"\x1b_Oi=8,p=5;EINVAL\x1b\\",
        );
        assert_eq!(terminal.placements(), original);
        send_apc(
            &mut terminal,
            b"\x1b_Oa=T,i=8,p=3,r=1,c=1,C=1;bmV3\x1b\\",
            b"\x1b_Oi=8,p=3;OK\x1b\\",
        );
        let revised = terminal.placements();
        assert_eq!(revised.len(), 1);
        assert_eq!(terminal.apc_document(&revised[0].id).unwrap().text(), "new");
        assert!(
            original
                .iter()
                .all(|position| terminal.apc_document(&position.id).is_none())
        );
    }
}
