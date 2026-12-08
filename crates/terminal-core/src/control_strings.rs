#![forbid(unsafe_code)]

use crate::{
    Screen,
    clipboard::{ClipboardCommand, password},
    directory::DirectoryReport,
    ghostty::{NativeEvent, RowCommand, SYNCHRONIZED_OUTPUT_MODE},
    kitty_drop::{DropRequest, KittyDrop},
};
use vte::{Params, Parser, Perform};

pub(crate) const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// The boundary observer does not own or render a VT grid. It only lets the
/// pane apply host policy before or after the byte that Ghostty interprets.
#[derive(Default)]
pub(crate) struct ControlStrings {
    parser: Parser,
    preceding: Option<u8>,
    margin_commands_seen: bool,
    status_request: bool,
    status_waiting_for_st: Vec<Vec<u8>>,
    clipboard_waiting_for_st: Option<ClipboardCommand>,
    user_var_waiting_for_st: Option<(String, String)>,
    user_var_events: Vec<(String, String)>,
    drop_waiting_for_st: Option<DropRequest>,
    program_status_waiting_for_st: Option<DeferredStatus>,
}

enum DeferredStatus {
    Event(NativeEvent),
    PromptStart,
}

enum Boundary {
    Rows(RowCommand),
    Screen {
        reset_fraction: bool,
        win32: Option<bool>,
    },
    Hold,
    ScrollbackErase,
    Directory(Option<DirectoryReport>),
    UserVar(String, String),
    StatusString,
    Clipboard(ClipboardCommand),
    KittyDrop(DropRequest),
    ProgramStatus,
    PromptStart,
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
            [b"52", _, b"?"] => Some(Boundary::Clipboard(ClipboardCommand::LegacyRead)),
            [b"52", b"c" | b"", payload]
                if payload.len() <= MAX_CLIPBOARD_BYTES.div_ceil(3) * 4 =>
            {
                Some(Boundary::Clipboard(ClipboardCommand::LegacyWrite))
            }
            [b"5522", metadata, ..] => Some(Boundary::Clipboard(ClipboardCommand::Kitty(
                password(metadata).map(<[u8]>::to_vec),
            ))),
            [b"72", fields] => DropRequest::parse(fields, b"").map(Boundary::KittyDrop),
            [b"72", fields, payload] => {
                DropRequest::parse(fields, payload).map(Boundary::KittyDrop)
            }
            [b"1337", field] if field.starts_with(b"SetUserVar=") => {
                crate::user_vars::parse(field).map(|(name, value)| Boundary::UserVar(name, value))
            }
            [b"1337", ..] => Some(Boundary::Directory(None)),
            [b"7501", ..] => Some(Boundary::ProgramStatus),
            [b"133", b"A", ..] => Some(Boundary::PromptStart),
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
            if let Some((name, value)) = self.user_var_waiting_for_st.take()
                && data[0] == b'\\'
            {
                self.record_user_var(screen, name, value);
            }
            if let Some(request) = self.drop_waiting_for_st.take()
                && data[0] == b'\\'
            {
                screen.kitty_drop.respond(request, &mut screen.pty_replies);
            }
            if let Some(status) = self.program_status_waiting_for_st.take()
                && data[0] == b'\\'
            {
                match status {
                    DeferredStatus::Event(event) => screen.apply_native_event(event, None),
                    DeferredStatus::PromptStart => Self::expire_program_status(screen),
                }
            }
            if let Some(command) = self.clipboard_waiting_for_st.take() {
                // Ghostty dispatches at ESC. Wait for ST before accessing the clipboard.
                if data[0] == b'\\' || matches!(command, ClipboardCommand::LegacyRead) {
                    apply_clipboard(screen, command, 0x1b);
                } else {
                    screen.ghostty.write(&[0x1b]);
                }
            }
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
                    let ris = *final_byte == b'c';
                    if ris {
                        screen.collect_native_events();
                    }
                    screen
                        .ghostty
                        .write_screen_change(std::slice::from_ref(final_byte));
                    if reset_fraction {
                        screen.scroll_fraction = 0.0;
                    }
                    if ris {
                        screen.ghostty.reset_search_capture_after_ris();
                        screen.kitty_drop.reset_transfer();
                        KittyDrop::discard_unwritten_data(&mut screen.pty_replies);
                    }
                }
                Some(Boundary::UserVar(name, value)) => {
                    screen.ghostty.write(chunk);
                    match chunk.last() {
                        Some(7) => self.record_user_var(screen, name, value),
                        Some(0x1b) => self.user_var_waiting_for_st = Some((name, value)),
                        _ => {}
                    }
                }
                Some(Boundary::Directory(report)) => {
                    screen.ghostty.write(chunk);
                    screen.collect_native_events_for_directory(report);
                }
                Some(Boundary::ScrollbackErase) => screen.ghostty.write_scrollback_erase(chunk),
                Some(Boundary::StatusString) => self.status_reply(screen, chunk),
                Some(Boundary::Clipboard(command)) => {
                    let (terminator, prefix) = chunk.split_last().unwrap();
                    screen.ghostty.write(prefix);
                    match terminator {
                        0x07 => apply_clipboard(screen, command, *terminator),
                        0x1b => self.clipboard_waiting_for_st = Some(command),
                        _ => screen.ghostty.write(std::slice::from_ref(terminator)),
                    }
                }
                Some(Boundary::KittyDrop(request)) => {
                    screen.ghostty.write(chunk);
                    screen.collect_native_events();
                    if chunk.last() == Some(&0x1b) {
                        self.drop_waiting_for_st = Some(request);
                    }
                }
                Some(Boundary::ProgramStatus) if chunk.last() == Some(&0x1b) => {
                    self.defer_program_status(screen, chunk);
                }
                Some(Boundary::PromptStart) => {
                    screen.ghostty.write(chunk);
                    match chunk.last() {
                        Some(0x07) => Self::expire_program_status(screen),
                        Some(0x1b) => {
                            self.program_status_waiting_for_st = Some(DeferredStatus::PromptStart);
                        }
                        _ => {}
                    }
                }
                _ => screen.ghostty.write(chunk),
            }
            self.preceding = last_parameter_byte(chunk).or(self.preceding);
            screen.observe_render_hold();
            changed |= !held || screen.ghostty.hold_deadline().is_none();
            data = rest;
        }
        changed
    }

    fn record_user_var(&mut self, screen: &mut Screen, name: String, value: String) {
        crate::UserVars::update(&mut screen.user_vars, &name, &value);
        self.user_var_events.push((name, value));
    }

    pub(crate) fn drain_user_var_events(&mut self) -> impl Iterator<Item = (String, String)> + '_ {
        self.user_var_events.drain(..)
    }

    fn defer_program_status(&mut self, screen: &mut Screen, chunk: &[u8]) {
        let (escape, prefix) = chunk.split_last().unwrap();
        screen.ghostty.write(prefix);
        screen.collect_native_events();
        screen.ghostty.write(std::slice::from_ref(escape));
        // Ghostty dispatches OSC at ESC. Only publish the report or feature
        // reply once the following backslash completes ST.
        for event in screen.ghostty.take_events() {
            if matches!(event, NativeEvent::ProgramStatus(_))
                || matches!(&event, NativeEvent::PtyWrite(reply) if reply.starts_with(b"\x1b]7501;?:"))
            {
                self.program_status_waiting_for_st = Some(DeferredStatus::Event(event));
            } else {
                screen.apply_native_event(event, None);
            }
        }
    }

    fn expire_program_status(screen: &mut Screen) {
        screen.collect_native_events();
        screen.program_status.expire_transient();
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

fn apply_clipboard(screen: &mut Screen, command: ClipboardCommand, terminator: u8) {
    if let Some(text) = screen
        .ghostty
        .write_clipboard_terminator(command, terminator)
    {
        screen.clipboard_write = Some(text);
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
    fn program_status_reports_and_queries_wait_for_the_complete_terminator() {
        let size = Size::new(10, 2).unwrap();
        for end in [b"\x07".as_slice(), b"\x1b\\"] {
            let report = [
                b"\x1b]7501;state=working:app=cargo:progress=42".as_slice(),
                end,
            ]
            .concat();
            let query = [b"\x1b]7501;?".as_slice(), end].concat();
            let expected = [
                b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth"
                    .as_slice(),
                end,
            ]
            .concat();
            for split in 0..report.len() {
                let mut screen = Screen::new(size).unwrap();
                let mut controls = ControlStrings::default();
                controls.advance(&mut screen, &report[..split]);
                assert!(screen.take_replies().is_empty());
                assert_eq!(screen.program_status.summary(), None, "split {split}");
                controls.advance(&mut screen, &report[split..]);
                assert!(screen.take_replies().is_empty());
                assert_eq!(
                    screen.program_status.summary().as_deref(),
                    Some("Working 42% — cargo"),
                    "split {split}"
                );
            }
            for split in 0..query.len() {
                let mut screen = Screen::new(size).unwrap();
                let mut controls = ControlStrings::default();
                controls.advance(&mut screen, &query[..split]);
                assert!(screen.take_replies().is_empty(), "split {split}");
                controls.advance(&mut screen, &query[split..]);
                assert_eq!(screen.take_replies(), std::slice::from_ref(&expected));
                controls.advance(&mut screen, &expected);
                assert!(
                    screen.take_replies().is_empty(),
                    "an echoed reply is not a query"
                );
            }
        }
    }

    #[test]
    fn program_status_prompt_expiry_and_reset_follow_stream_order() {
        let mut screen = Screen::new(Size::new(20, 4).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(
            &mut screen,
            b"\x1b]7501;state=done:id=build\x07\x1b]7501;state=working\x07\x1b[?1049h\x1b[!p\x1b[?1049l\x1b]133;P;k=r\x07\x1b]133;A\x1b",
        );
        assert!(screen.take_replies().is_empty());
        assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
        controls.advance(&mut screen, b"\\");
        assert_eq!(
            screen.program_status.summary().as_deref(),
            Some("Done — build")
        );
        controls.advance(
            &mut screen,
            b"\x1b]7501;state=error:id=before-reset\x07\x1bc\x1b]7501;state=idle:app=shell\x07",
        );
        assert!(screen.take_replies().is_empty());
        assert_eq!(
            screen.program_status.summary().as_deref(),
            Some("Idle — shell")
        );
        controls.advance(
            &mut screen,
            b"\x1b]7501;state=blocked:id=old\x07\x1b]133;A\x07\x1b]7501;state=working:app=next\x07",
        );
        assert!(screen.take_replies().is_empty());
        assert_eq!(
            screen.program_status.summary().as_deref(),
            Some("Working — next")
        );
    }

    #[test]
    fn program_status_ignores_cancelled_oversized_and_malformed_sequences() {
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b]7501;state=working\x07");
        for sequence in [
            b"\x1b]7501;state=clear\x1b[0m".as_slice(),
            b"\x1b]7501;state=clear\x18",
            b"\x1b]7501;state=clear\x1a",
            b"\x1b]7501;state=clear:msg=Cg==\x07",
            b"\x1b]7501;?\x1b[0m",
            b"\x1b]133;A\x1b[0m",
            b"\x1b]133;A\x18",
        ] {
            for byte in sequence {
                controls.advance(&mut screen, std::slice::from_ref(byte));
                assert!(screen.take_replies().is_empty(), "{sequence:?}");
                assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
            }
        }
        let prefix = "\x1b]7501;state=blocked:future=";
        let padding = "x".repeat(4096 - prefix.len() - 2);
        let too_long = format!("{prefix}{padding}x\x1b\\");
        controls.advance(&mut screen, too_long.as_bytes());
        assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
        let within_limit = format!("{prefix}{padding}\x1b\\");
        controls.advance(&mut screen, within_limit.as_bytes());
        assert_eq!(screen.program_status.summary().as_deref(), Some("Blocked"));
    }

    #[test]
    fn user_var_accepts_complete_bel_or_st_and_rejects_malformed_updates() {
        let mut screen = Screen::new(crate::Size::new(20, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for byte in b"\x1b]1337;SetUserVar=key=5pel5pys\x1b" {
            controls.advance(&mut screen, std::slice::from_ref(byte));
        }
        assert!(screen.user_vars.is_empty());
        assert_eq!(controls.drain_user_var_events().next(), None);
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=YQ==\x1bX");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=!!!\x07");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=5pel5pys\x07");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=\x07");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "");
        assert_eq!(
            controls.drain_user_var_events().collect::<Vec<_>>(),
            ["日本", "日本", ""].map(|value| ("key".to_owned(), value.to_owned()))
        );
    }

    #[test]
    fn osc52_delivers_unicode_only_after_a_complete_terminator() {
        for (sequence, text) in [
            (b"\x1b]52;c;5pel5pys6Kqe8J+YgA==\x07".as_slice(), "日本語😀"),
            (
                b"\x1b]52;;5pel5pys6Kqe8J+YgA==\x1b\\".as_slice(),
                "日本語😀",
            ),
            (b"\x1b]52;c;\x07".as_slice(), ""),
        ] {
            for split in 0..sequence.len() {
                let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
                let mut controls = ControlStrings::default();
                controls.advance(&mut screen, &sequence[..split]);
                assert_eq!(screen.clipboard_write, None, "split {split}");
                controls.advance(&mut screen, &sequence[split..]);
                assert_eq!(
                    screen.clipboard_write.as_deref(),
                    Some(text),
                    "split {split}"
                );
                assert!(screen.take_replies().is_empty());
            }
        }
    }

    #[test]
    fn osc52_ignores_reads_invalid_text_and_cancelled_writes() {
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for sequence in [
            b"\x1b]52;c;?\x07".as_slice(),
            b"\x1b]52;p;YQ==\x07",
            b"\x1b]52;c;invalid!\x07",
            b"\x1b]52;c;/w==\x07",
            b"\x1b]52;c;YQBi\x07",
            b"\x1b]52;c;YQ==\x18",
            b"\x1b]52;c;YQ==\x1b[0m",
        ] {
            for byte in sequence {
                controls.advance(&mut screen, std::slice::from_ref(byte));
            }
            assert_eq!(screen.clipboard_write, None, "{sequence:?}");
            assert!(screen.take_replies().is_empty(), "{sequence:?}");
        }
    }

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
