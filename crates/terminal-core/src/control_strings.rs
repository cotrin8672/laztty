#![forbid(unsafe_code)]

use crate::{
    Screen,
    directory::DirectoryReport,
    ghostty::{RowCommand, SYNCHRONIZED_OUTPUT_MODE},
};
use vte::{Params, Parser, Perform};

/// The boundary observer does not own or render a VT grid. It only lets the
/// pane apply host policy before or after the byte that Ghostty interprets.
#[derive(Default)]
pub(crate) struct ControlStrings {
    parser: Parser,
    preceding: Option<u8>,
    margin_commands_seen: bool,
    status_request: bool,
    status_waiting_for_st: Vec<Vec<u8>>,
}

#[derive(Clone, Copy)]
enum Boundary {
    Rows(RowCommand),
    Screen {
        reset_fraction: bool,
        win32: Option<bool>,
    },
    Hold,
    ScrollbackErase,
    Directory(Option<DirectoryReport>),
    StatusString,
}

struct Receiver<'a> {
    boundary: Option<Boundary>,
    margin_commands_seen: &'a mut bool,
    watch_tail: bool,
    status_request: &'a mut bool,
}

impl Perform for Receiver<'_> {
    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        *self.status_request =
            !ignore && intermediates == b"$" && action == 'q' && params.iter().eq([&[0][..]]);
    }

    fn unhook(&mut self) {
        if std::mem::take(self.status_request) {
            self.boundary = Some(Boundary::StatusString);
        }
    }

    fn execute(&mut self, byte: u8) {
        if (*self.margin_commands_seen || self.watch_tail) && is_index(byte) {
            self.boundary = Some(Boundary::Rows(RowCommand::Index));
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore || !intermediates.is_empty() {
            return;
        }
        self.boundary = match byte {
            b'c' => {
                *self.margin_commands_seen = false;
                Some(Boundary::Screen {
                    reset_fraction: true,
                    win32: Some(false),
                })
            }
            b'M' => Some(Boundary::Rows(RowCommand::ReverseIndex)),
            b'D' | b'E' if *self.margin_commands_seen || self.watch_tail => {
                Some(Boundary::Rows(RowCommand::Index))
            }
            _ => None,
        };
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        if action == 'J' && matches!(intermediates, b"" | b"?") && params.iter().eq([&[3][..]]) {
            self.boundary = Some(Boundary::ScrollbackErase);
            return;
        }
        if intermediates.is_empty() {
            if matches!(action, 'r' | 's') {
                *self.margin_commands_seen |= params.iter().flatten().any(|value| *value != 0);
                self.boundary = Some(Boundary::Screen {
                    reset_fraction: false,
                    win32: None,
                });
            } else {
                self.boundary = RowCommand::parse(action, params).map(Boundary::Rows);
            }
        } else if intermediates == b"!" && action == 'p' {
            self.boundary = Some(Boundary::Screen {
                reset_fraction: false,
                win32: None,
            });
        } else if intermediates == b"?" && matches!(action, 'h' | 'l' | 'r') {
            let reset_fraction = params
                .iter()
                .any(|param| matches!(param, [47 | 1047 | 1049]));
            let win32 = (matches!(action, 'h' | 'l') && params.iter().any(|param| param == [9001]))
                .then_some(action == 'h');
            if reset_fraction
                || win32.is_some()
                || params.iter().any(|param| matches!(param, [3 | 69]))
            {
                self.boundary = Some(Boundary::Screen {
                    reset_fraction,
                    win32,
                });
            } else if params
                .iter()
                .any(|param| param == [SYNCHRONIZED_OUTPUT_MODE])
            {
                self.boundary = Some(Boundary::Hold);
            }
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        self.boundary = match params {
            [b"7", ..] => Some(Boundary::Directory(Some(DirectoryReport::FileUri))),
            [b"9", b"9", ..] => Some(Boundary::Directory(Some(DirectoryReport::WindowsPath))),
            [b"1337", ..] => Some(Boundary::Directory(None)),
            _ => None,
        };
    }

    fn terminated(&self) -> bool {
        self.boundary.is_some()
    }
}

impl ControlStrings {
    pub(crate) fn advance(&mut self, screen: &mut Screen, mut data: &[u8]) -> bool {
        let mut changed = false;
        while !data.is_empty() {
            if !self.status_waiting_for_st.is_empty() {
                let replies = std::mem::take(&mut self.status_waiting_for_st);
                if data[0] == b'\\' {
                    screen.pty_replies.extend(replies);
                }
            }
            let held = screen.ghostty.hold_deadline().is_some();
            let watch_tail = screen.ghostty.alternate_tail_at_risk();
            let watch_index = self.margin_commands_seen || watch_tail;
            let plain = data.is_ascii()
                && !data.contains(&0x1b)
                && (!watch_index || !data.iter().copied().any(is_index))
                && screen.ghostty.at_ground();
            if plain && !self.status_request {
                // Between sequences ASCII text does not carry observer state.
                // Native ground is authoritative even after malformed input.
                self.parser = Parser::new();
                screen.ghostty.write(data);
                return changed || !held;
            }
            let mut receiver = Receiver {
                boundary: None,
                margin_commands_seen: &mut self.margin_commands_seen,
                watch_tail,
                status_request: &mut self.status_request,
            };
            let n = self.parser.advance_until_terminated(&mut receiver, data);
            let boundary = receiver.boundary;
            let (chunk, rest) = data.split_at(n);
            match boundary {
                Some(Boundary::Rows(command)) => {
                    let preceding = last_parameter_byte(&chunk[..n - 1]).or(self.preceding);
                    let command =
                        command.with_implicit_count(matches!(preceding, Some(b'[' | 0x9b)));
                    screen.ghostty.write_row_command(chunk, command);
                }
                Some(Boundary::Screen {
                    reset_fraction,
                    win32,
                }) => {
                    let (final_byte, prefix) = chunk.split_last().unwrap();
                    screen.ghostty.write(prefix);
                    if let Some(enabled) = win32 {
                        screen.ghostty.set_win32_input(enabled);
                    }
                    screen
                        .ghostty
                        .write_screen_change(std::slice::from_ref(final_byte));
                    if reset_fraction {
                        screen.scroll_fraction = 0.0;
                    }
                }
                Some(Boundary::Directory(report)) => {
                    screen.ghostty.write(chunk);
                    screen.collect_native_events_for_directory(report);
                }
                Some(Boundary::ScrollbackErase) => screen.ghostty.write_scrollback_erase(chunk),
                Some(Boundary::StatusString) => self.status_reply(screen, chunk),
                _ => screen.ghostty.write(chunk),
            }
            self.preceding = last_parameter_byte(chunk).or(self.preceding);
            screen.observe_render_hold();
            changed |= !held || screen.ghostty.hold_deadline().is_none();
            data = rest;
        }
        changed
    }

    fn status_reply(&mut self, screen: &mut Screen, chunk: &[u8]) {
        let (terminator, prefix) = chunk.split_last().unwrap();
        screen.ghostty.write(prefix);
        screen.collect_native_events();
        let first = screen.pty_replies.len();
        screen.ghostty.write(std::slice::from_ref(terminator));
        screen.collect_native_events();
        let mut replies = screen.pty_replies.split_off(first);
        // Ghostty forwards the DCS response on unhook. Only publish after
        // receiving ST, and complete SGR 58 using its typed cursor style.
        if let Some(underline) = screen.ghostty.underline_color_status() {
            for reply in &mut replies {
                if reply.starts_with(b"\x1bP1$r")
                    && reply.ends_with(b"m\x1b\\")
                    && !reply.windows(4).any(|bytes| bytes == b";58:")
                {
                    let end = reply.len() - 3;
                    reply.splice(end..end, underline.bytes());
                }
            }
        }
        match terminator {
            0x1b => self.status_waiting_for_st = replies,
            0x9c => screen.pty_replies.extend(replies),
            _ => {}
        }
    }
}

fn last_parameter_byte(data: &[u8]) -> Option<u8> {
    data.iter()
        .copied()
        .rfind(|byte| *byte >= b' ' && *byte != 0x7f)
}

fn is_index(byte: u8) -> bool {
    matches!(byte, b'\n' | 0x0b | 0x0c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Size, WebviewChange, WebviewState, inline_anchors::InlineTicket};

    const INSTANCE: &[u8] = b"0123456789abcdef0123456789abcdef";
    const MOUNT: &[u8] = b"\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=1,c=2\x1b\\";

    #[test]
    fn alternate_exit_retires_the_mount_before_reentry_across_pty_splits() {
        let output = [
            b"\x1b[?47s\x1b[?47h\x1b[2;3H".as_slice(),
            MOUNT,
            b"\x1b[?47r\x1b[?47hleft and right",
        ]
        .concat();
        let size = Size::new(20, 8).unwrap();
        let id = InlineTicket::parse(INSTANCE).unwrap();
        for split in 0..=output.len() {
            let mut screen = Screen::new(size).unwrap();
            assert!(screen.ghostty.register(id));
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &output[..split]);
            controls.advance(&mut screen, &output[split..]);
            assert_eq!(
                screen.ghostty.state(id),
                WebviewState::Unplaced,
                "split {split}"
            );
            assert_eq!(
                screen.ghostty.take_changes(),
                [
                    WebviewChange::Mounted {
                        instance: id.as_str().to_owned(),
                        rows: 1,
                        cols: 2
                    },
                    WebviewChange::Evicted {
                        instances: vec![id.as_str().to_owned()]
                    },
                ],
                "split {split}"
            );
        }
    }

    #[test]
    fn late_registration_retains_history_and_accepts_the_next_complete_apc() {
        let size = Size::new(24, 3).unwrap();
        let id = InlineTicket::parse(INSTANCE).unwrap();
        let mut screen = Screen::new(size).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(
            &mut screen,
            b"early output\r\nsecond\r\nthird\r\nfourth\r\n",
        );
        controls.advance(&mut screen, &MOUNT[..MOUNT.len() - 1]);
        assert!(screen.ghostty.register(id));
        assert_eq!(screen.ghostty.history_rows(), 2);
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
        controls.advance(&mut screen, &MOUNT[..MOUNT.len() - 1]);
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.ghostty.state(id), WebviewState::Visible);
    }

    #[test]
    fn reports_current_attributes_at_query_boundary_across_pty_reads() {
        let output = b"\x1b[1;4:3;38;5;200;58:2::1:2:3m\x1bP$qm\x1b\\\x1b[0m\x1bP$qm\x1b\\\x1bP$qz\x1b\\\x1bP$qm\x18";
        let mut prior = None;
        for size in [1, 7, output.len()] {
            let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            for chunk in output.chunks(size) {
                controls.advance(&mut screen, chunk);
            }
            let replies = screen.take_replies();
            assert_eq!(replies.len(), 3, "{replies:?}");
            assert_eq!(replies[0], b"\x1bP1$r0;1;4:3;38:5:200;58:2::1:2:3m\x1b\\");
            assert_eq!(replies[1], b"\x1bP1$r0m\x1b\\");
            assert_eq!(replies[2], b"\x1bP0$r\x1b\\");
            if let Some(prior) = &prior {
                assert_eq!(&replies, prior);
            }
            prior = Some(replies);
        }
    }
}
