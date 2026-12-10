#![forbid(unsafe_code)]

#[derive(Clone, Copy, Default)]
pub(in crate::ghostty) enum KittyApcPrefix {
    #[default]
    None,
    Escape,
    Apc,
    Key,
    Metadata,
    MoreEquals,
    MoreZero,
    PossibleTransfer,
}

impl KittyApcPrefix {
    pub(in crate::ghostty) fn may_have_partial_image(self) -> bool {
        matches!(self, Self::PossibleTransfer)
    }

    fn in_metadata(self) -> bool {
        matches!(
            self,
            Self::Key | Self::Metadata | Self::MoreEquals | Self::MoreZero
        )
    }

    pub(in crate::ghostty) fn observe(&mut self, input: &[u8]) {
        if self.may_have_partial_image() {
            return;
        }
        for &byte in input {
            *self = match (*self, byte) {
                (_, 0x1b) => Self::Escape,
                // A C1 introducer can start an APC or leave a current APC
                // unchanged. Keep the guard if a header is already in progress.
                (state, 0x98 | 0x9e | 0x9f) if state.in_metadata() => Self::PossibleTransfer,
                (_, 0x98 | 0x9e | 0x9f) | (Self::Escape, b'X' | b'^' | b'_') => Self::Apc,
                (Self::Escape, 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f | 0xa0..=0xff) => {
                    Self::Escape
                }
                (state, 0xa0..=0xff) if state.in_metadata() || matches!(state, Self::Apc) => state,
                (_, 0x18 | 0x1a | 0x80..=0x9f) => Self::None,
                (Self::Apc, b'G') => Self::Key,
                // A new key follows G or a comma. The first semicolon
                // starts payload unless Ghostty is already ignoring invalid
                // keys, in which case it cannot recognize any further keys.
                (state, b';') if state.in_metadata() => Self::None,
                (state, b',') if state.in_metadata() => Self::Key,
                (Self::Key, b'm') => Self::MoreEquals,
                (Self::MoreEquals, b'=') => Self::MoreZero,
                (Self::MoreZero, b'0') => Self::MoreZero,
                // Ghostty creates unfinished image storage only when m is
                // nonzero. Treat any value beyond decimal zero as possible.
                (Self::MoreZero, _) => Self::PossibleTransfer,
                (state, _) if state.in_metadata() => Self::Metadata,
                _ => Self::None,
            };
            if self.may_have_partial_image() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Screen, Size,
        control_strings::ControlStrings,
        ghostty::{
            Terminal,
            search_capture::{SearchCapture, primary_pages},
        },
        inline_anchors::InlineTicket,
    };

    const HISTORY: &[u8] = b"A\r\nB\r\nC\r\nD\r\nE\r\nF\r\n";
    const QUERY: &[u8] = b"\x1b_Ga=q,i=42,f=24,s=1,v=1;mAAA\x1b\\";
    const TRANSMIT: &[u8] = b"\x1b_Ga=t,i=1,f=24,s=1,v=1,m=0;mAAA\x1b\\";
    const DELETE: &[u8] = b"\x1b_Ga=d,d=I,i=1,q=2;\x1b\\";
    const PARTIAL: &[u8] = b"\x1b_Ga=t,f=24,s=2,v=1,i=1,m=1,q=2;AAAA\x1b\\";

    fn history(registered: bool) -> Terminal {
        let mut terminal = Terminal::new(Size::new(20, 3).unwrap()).unwrap();
        if registered {
            let instance = InlineTicket::parse(b"0123456789abcdef0123456789abcdef").unwrap();
            assert!(terminal.register(instance));
        }
        terminal.write(HISTORY);
        terminal
    }

    #[test]
    fn detects_possible_m_keys_in_split_metadata() {
        for (input, pending) in [
            (QUERY, false),
            (TRANSMIT, false),
            (DELETE, false),
            (PARTIAL, true),
            (b"\x1b\x00_\xa0Gm\xa0=\xff1;AAAA\x1b\\", true),
            (b"\x1bXGm=1;AAAA\x1b\\", true),
            (b"\x1b^Gm=1;AAAA\x1b\\", true),
            (b"\x98Gm=1;AAAA\x1b\\", true),
            (b"\x9eGm=1;AAAA\x1b\\", true),
            (b"\x9fGm=1;AAAA\x1b\\", true),
            (b"\x1b_Ga=t,\x9fm=1;AAAA\x1b\\", true),
            (b"\x1b_Gm=00;AAAA\x1b\\", false),
            (b"\x1b_Gm=2;AAAA\x1b\\", true),
            (b"\x1b_Gm=1,m=0;AAAA\x1b\\", true),
            (b"\x1b_Ga=t,m=\x9c", false),
            (b"\x1b_Ga=d,d=m;AAAA\x1b\\", false),
            (b"\x1b_Gaaaaaaaaaaaa;m=1;AAAA\x1b\\", false),
            (b"\x1b_Ounmount\x1b\\plain Gm=1\x1b_\x18Gm=1", false),
        ] {
            for split in 0..=input.len() {
                let mut detector = KittyApcPrefix::default();
                detector.observe(&input[..split]);
                detector.observe(&input[split..]);
                assert_eq!(
                    detector.may_have_partial_image(),
                    pending,
                    "{input:?} at {split}"
                );
            }
        }
    }

    #[test]
    fn whole_query_and_deleted_single_transfer_allow_snapshot_search() {
        for registered in [false, true] {
            let mut terminal = history(registered);
            for byte in QUERY.chunks(1) {
                terminal.write(byte);
            }
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Snapshot(_))
            ));

            terminal.write(TRANSMIT);
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Rendered(_))
            ));
            assert!(!terminal.kitty_apc.may_have_partial_image());

            terminal.write(DELETE);
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Snapshot(_))
            ));

            terminal.write(&[QUERY, TRANSMIT, DELETE].concat());
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Snapshot(_))
            ));
        }
    }

    #[test]
    fn search_projects_text_during_partial_kitty_transfers_on_either_screen() {
        for (registered, alternate, introducer) in [
            (false, false, b"\x1b_".as_slice()),
            (true, true, b"\x1b_"),
            (false, true, b"\x1b^"),
            (true, false, b"\x1bX"),
            (false, false, b"\x1b[\x9f"),
        ] {
            let mut terminal = history(registered);
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Snapshot(_))
            ));
            if alternate {
                terminal.write(b"\x1b[?47h");
            }
            terminal.write(QUERY);
            for byte in introducer.chunks(1) {
                terminal.write(byte);
            }
            terminal.write(b"Ga=t,f=24,s=2,v=1,i=1,m");
            terminal.write(b"=\xa01,q=2;AAAA\x1b\\");
            if alternate {
                terminal.write(b"\x1b[?47l");
            }
            assert!(!terminal.native.alternate() && terminal.at_ground());
            // The typed native image byte counter excludes an unfinished
            // transfer, but its serialized record is outside the text format.
            let raw = terminal.native.capture_snapshot(1024).unwrap();
            assert!(
                primary_pages(&raw).is_none(),
                "{registered} {alternate} {introducer:?}"
            );
            assert!(matches!(
                terminal.search_capture(),
                Some(SearchCapture::Rendered(_))
            ));
        }
    }

    #[test]
    fn only_a_full_reset_clears_the_partial_transfer_guard() {
        let mut screen = Screen::new(Size::new(20, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        let ris = b"\x1bc".as_slice();
        let finish = b"\x1b_Gm=0;AAAA\x1b\\".as_slice();

        controls.advance(
            &mut screen,
            &[HISTORY, PARTIAL, finish, DELETE, b"\x1b[!p"].concat(),
        );
        let raw = screen.ghostty.native.capture_snapshot(1024).unwrap();
        assert!(primary_pages(&raw).is_some());
        assert!(matches!(
            screen.ghostty.search_capture(),
            Some(SearchCapture::Rendered(_))
        ));

        controls.advance(&mut screen, &[ris, HISTORY, QUERY].concat());
        assert!(matches!(
            screen.ghostty.search_capture(),
            Some(SearchCapture::Snapshot(_))
        ));

        controls.advance(&mut screen, &[ris, HISTORY, QUERY, PARTIAL].concat());
        assert!(matches!(
            screen.ghostty.search_capture(),
            Some(SearchCapture::Rendered(_))
        ));
    }

    #[test]
    fn synchronized_output_keeps_the_kitty_query_reply() {
        let mut screen = Screen::new(Size::new(20, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(
            &mut screen,
            &[HISTORY, b"\x1b[?2026h", QUERY, b"\x1b[?2026l"].concat(),
        );
        assert_eq!(screen.take_replies(), [b"\x1b_Gi=42;OK\x1b\\".to_vec()]);
        assert!(screen.ghostty.hold_deadline().is_none());
        assert!(matches!(
            screen.ghostty.search_capture(),
            Some(SearchCapture::Snapshot(_))
        ));
    }
}
