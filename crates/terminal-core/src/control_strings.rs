#![forbid(unsafe_code)]

use crate::{
    Screen,
    clipboard::{ClipboardCommand, password},
    directory::DirectoryReport,
    ghostty::{RowCommand, SYNCHRONIZED_OUTPUT_MODE},
    kitty_drop::{DropRequest, KittyDrop},
    multiple_cursors::CsiCapture,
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
    waiting_for_st: Option<WaitingForSt>,
    mc_capture: CsiCapture,
}

enum WaitingForSt {
    Osc(OscEffect),
    StatusReplies(Vec<Vec<u8>>),
}

enum OscEffect {
    Directory(DirectoryReport),
    UserVar(String, String),
    Clipboard(ClipboardCommand),
    /// OSC 52 query of the standard clipboard, answered after a host decision.
    ClipboardRead,
    KittyDrop(DropRequest),
    Native,
    PromptStart,
}

#[derive(Clone, Copy)]
enum ExtraCursorEffect {
    None,
    ClearOnScreenSwitch,
    Reset,
}

enum Boundary {
    Rows(RowCommand),
    Screen {
        reset_fraction: bool,
        win32: Option<bool>,
        extra_cursors: ExtraCursorEffect,
    },
    Hold,
    EraseDisplay {
        scrollback: bool,
    },
    MultipleCursors,
    StatusString,
    Osc(OscEffect),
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
                    extra_cursors: ExtraCursorEffect::Reset,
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
        // The bounded raw capture validates this CSI. VTE's 32-parameter
        // limit sets ignore even for a valid Kitty cursor batch.
        if intermediates == b"> " && action == 'q' {
            self.boundary = Some(Boundary::MultipleCursors);
            return;
        }
        if ignore {
            return;
        }
        if action == 'J' && matches!(intermediates, b"" | b"?") && params.iter().eq([&[3][..]]) {
            self.boundary = Some(Boundary::EraseDisplay { scrollback: true });
            return;
        }
        if action == 'J'
            && intermediates.is_empty()
            && params.iter().any(|param| matches!(param, [2 | 22]))
        {
            self.boundary = Some(Boundary::EraseDisplay { scrollback: false });
            return;
        }
        if intermediates.is_empty() {
            if matches!(action, 'r' | 's') {
                *self.margin_commands_seen |= params.iter().flatten().any(|value| *value != 0);
                self.boundary = Some(Boundary::Screen {
                    reset_fraction: false,
                    win32: None,
                    extra_cursors: ExtraCursorEffect::None,
                });
            } else {
                self.boundary = RowCommand::parse(action, params).map(Boundary::Rows);
            }
        } else if intermediates == b"!" && action == 'p' {
            self.boundary = Some(Boundary::Screen {
                reset_fraction: false,
                win32: None,
                extra_cursors: ExtraCursorEffect::Reset,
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
                    extra_cursors: if reset_fraction {
                        ExtraCursorEffect::ClearOnScreenSwitch
                    } else {
                        ExtraCursorEffect::None
                    },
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
            [b"7", ..] => Some(OscEffect::Directory(DirectoryReport::FileUri)),
            [b"9", b"9", ..] => Some(OscEffect::Directory(DirectoryReport::WindowsPath)),
            [b"52", b"c" | b"", b"?"] => Some(OscEffect::ClipboardRead),
            [b"52", _, b"?"] => Some(OscEffect::Clipboard(ClipboardCommand::LegacyRead)),
            [b"52", b"c" | b"", _] => Some(OscEffect::Clipboard(ClipboardCommand::LegacyWrite)),
            [b"5522", metadata, ..] => Some(OscEffect::Clipboard(ClipboardCommand::Kitty(
                password(metadata).map(<[u8]>::to_vec),
            ))),
            [b"72", fields] => DropRequest::parse(fields, b"").map(OscEffect::KittyDrop),
            // Error descriptions may contain the parameter separator.
            [b"72", fields, payload @ ..] => {
                DropRequest::parse(fields, &payload.join(&b';')).map(OscEffect::KittyDrop)
            }
            [b"1337", field] if field.starts_with(b"SetUserVar=") => {
                crate::user_vars::parse(field).map(|(name, value)| OscEffect::UserVar(name, value))
            }
            [b"133", b"A", ..] => Some(OscEffect::PromptStart),
            [b"9", b"4", ..] | [b"0" | b"2" | b"133" | b"7501", ..] => Some(OscEffect::Native),
            _ => None,
        }
        .map(Boundary::Osc);
    }

    fn terminated(&self) -> bool {
        self.boundary.is_some()
    }
}

impl ControlStrings {
    pub(crate) fn advance(&mut self, screen: &mut Screen, mut data: &[u8]) -> bool {
        let mut changed = false;
        while !data.is_empty() {
            match (self.waiting_for_st.take(), data[0]) {
                (Some(WaitingForSt::Osc(effect)), b'\\') => self.finish_osc(screen, effect, 0x1b),
                (Some(WaitingForSt::Osc(_)), _) => {
                    // Ghostty dispatches an OSC at ESC. Cancel the OSC first,
                    // then give ESC back to the parser for the next sequence.
                    screen.ghostty.write(b"\x18\x1b");
                }
                (Some(WaitingForSt::StatusReplies(replies)), b'\\') => {
                    screen.pty_replies.extend(replies);
                }
                _ => {}
            }
            let held = screen.ghostty.hold_deadline().is_some();
            let watch_tail = screen.ghostty.alternate_tail_at_risk();
            let watch_index = self.margin_commands_seen || watch_tail;
            let plain = data.is_ascii()
                && !data.contains(&0x1b)
                && (!watch_index || !data.iter().copied().any(is_index))
                && screen.ghostty.at_ground();
            if plain && !self.status_request && self.mc_capture.is_idle() {
                // Between sequences ASCII text does not carry observer state.
                // Native ground is authoritative even after malformed input.
                self.parser = Parser::new();
                self.mc_capture.reset();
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
            self.mc_capture.advance(chunk);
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
                    extra_cursors,
                }) => {
                    let (final_byte, prefix) = chunk.split_last().unwrap();
                    screen.ghostty.write(prefix);
                    if let Some(enabled) = win32 {
                        screen.ghostty.set_win32_input(enabled);
                    }
                    let was_alternate = screen.ghostty.native().alternate();
                    let ris = *final_byte == b'c';
                    screen.collect_native_events();
                    let alternate = screen.ghostty.native().alternate();
                    screen
                        .ghostty
                        .write_screen_change(std::slice::from_ref(final_byte));
                    if !alternate && screen.ghostty.native().alternate() {
                        screen.command_running[1] = false;
                    }
                    if reset_fraction {
                        screen.scroll_fraction = 0.0;
                    }
                    match extra_cursors {
                        ExtraCursorEffect::Reset => screen.multiple_cursors.reset(),
                        ExtraCursorEffect::ClearOnScreenSwitch
                            if was_alternate != screen.ghostty.native().alternate() =>
                        {
                            screen.multiple_cursors.clear_immediately();
                        }
                        ExtraCursorEffect::None | ExtraCursorEffect::ClearOnScreenSwitch => {}
                    }
                    if ris {
                        screen.ghostty.reset_search_capture_after_ris();
                        screen.ghostty.reset_attached_history();
                        screen.kitty_drop.reset_transfer();
                        screen.clipboard_reads.reset();
                        KittyDrop::discard_unwritten_data(&mut screen.pty_replies);
                    }
                }
                Some(Boundary::EraseDisplay { scrollback }) => {
                    if scrollback {
                        screen.ghostty.write_scrollback_erase(chunk);
                    } else {
                        screen.ghostty.write(chunk);
                    }
                    screen.multiple_cursors.clear_immediately();
                }
                Some(Boundary::MultipleCursors) => {
                    let raw_params = self.mc_capture.take_ready();
                    screen.ghostty.write(chunk);
                    // Preserve FIFO ordering with native PTY replies (e.g. DA1).
                    screen.collect_native_events();
                    if let Some(raw_params) = raw_params {
                        let grid = screen.ghostty.native().grid_size();
                        let primary = screen.ghostty.native().cursor_position();
                        if let Some(reply) =
                            screen.multiple_cursors.apply(&raw_params, grid, primary)
                        {
                            screen.pty_replies.push(reply);
                        }
                    }
                }
                Some(Boundary::StatusString) => self.status_reply(screen, chunk),
                Some(Boundary::Osc(effect)) => {
                    let (terminator, prefix) = chunk.split_last().unwrap();
                    screen.ghostty.write(prefix);
                    match terminator {
                        0x07 => self.finish_osc(screen, effect, *terminator),
                        0x1b => self.waiting_for_st = Some(WaitingForSt::Osc(effect)),
                        _ => screen.ghostty.write(std::slice::from_ref(terminator)),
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
        if let Some(underline) = screen.ghostty.native().underline_color_status() {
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
            0x1b => self.waiting_for_st = Some(WaitingForSt::StatusReplies(replies)),
            0x9c => screen.pty_replies.extend(replies),
            _ => {}
        }
    }
    fn finish_osc(&mut self, screen: &mut Screen, effect: OscEffect, terminator: u8) {
        // Keep native callbacks and replies ordered ahead of this OSC's effects.
        screen.collect_native_events();
        if let OscEffect::Clipboard(command) = effect {
            if let Some(text) = screen
                .ghostty
                .write_clipboard_terminator(command, terminator)
            {
                screen.clipboard_write = Some(text);
            }
            screen.collect_native_events();
            return;
        }
        if let OscEffect::ClipboardRead = effect {
            // Ghostty completes the OSC without a read handler. The pane keeps
            // an owned query instead of replying inside the borrowed callback.
            screen
                .ghostty
                .write_clipboard_terminator(ClipboardCommand::LegacyRead, terminator);
            screen.collect_native_events();
            screen.clipboard_reads.query(terminator);
            return;
        }
        screen.ghostty.write(&[terminator]);
        let directory = match effect {
            OscEffect::Directory(report) => Some(report),
            _ => None,
        };
        screen.collect_native_events_for_directory(directory);
        match effect {
            OscEffect::UserVar(name, value) => {
                crate::UserVars::update(&mut screen.user_vars, &name, &value);
                screen
                    .shell_events
                    .push(crate::ShellEvent::UserVarSet { name, value });
            }
            OscEffect::KittyDrop(request) if terminator == 0x1b => {
                screen.kitty_drop.respond(request, &mut screen.pty_replies);
            }
            OscEffect::PromptStart => {
                screen.program_status.expire_transient();
                // A crashed editor cannot clear its marker, so the next prompt does.
                crate::UserVars::remove(&mut screen.user_vars, crate::UserVars::EDITOR_MARKER);
            }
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
        assert!(screen.shell_events.is_empty());
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=YQ==\x1bX");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=!!!\x07");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "日本");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=5pel5pys\x07");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=key=\x07");
        assert_eq!(screen.user_vars.iter().next().unwrap().1, "");
        assert_eq!(
            screen.shell_events,
            ["日本", "日本", ""].map(|value| crate::ShellEvent::UserVarSet {
                name: "key".into(),
                value: value.into(),
            })
        );
    }

    #[test]
    fn prompt_start_clears_only_the_editor_marker() {
        let mut screen = Screen::new(crate::Size::new(20, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        // dHJ1ZQ== is "true".
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=IS_NVIM=dHJ1ZQ==\x07");
        controls.advance(&mut screen, b"\x1b]1337;SetUserVar=other=dHJ1ZQ==\x07");
        controls.advance(&mut screen, b"\x1b]133;A\x07");
        let names: Vec<_> = screen
            .user_vars
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["other"]);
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
    fn osc52_query_is_held_until_the_complete_terminator_and_replies_once() {
        for (sequence, end) in [
            (b"\x1b]52;c;?\x07".as_slice(), b"\x07".as_slice()),
            (b"\x1b]52;;?\x1b\\", b"\x1b\\"),
            (b"\x1b]52;c;?\x1b\\", b"\x1b\\"),
        ] {
            for split in 0..sequence.len() {
                let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
                let mut controls = ControlStrings::default();
                controls.advance(&mut screen, &sequence[..split]);
                assert_eq!(screen.clipboard_reads.take_new(), None, "split {split}");
                controls.advance(&mut screen, &sequence[split..]);
                assert!(
                    screen.take_replies().is_empty(),
                    "no reply before a decision"
                );
                let id = screen.clipboard_reads.take_new().expect("owned query");
                assert_eq!(screen.clipboard_reads.take_new(), None, "announced once");
                let reply = screen.clipboard_reads.answer(id, Some("日本語")).unwrap();
                assert_eq!(reply, [b"\x1b]52;c;5pel5pys6Kqe".as_slice(), end].concat());
                assert_eq!(screen.clipboard_reads.answer(id, Some("again")), None);
                assert_eq!(screen.clipboard_write, None);
            }
        }
    }

    #[test]
    fn osc52_query_is_ignored_when_cancelled_or_for_other_targets() {
        let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for sequence in [
            b"\x1b]52;c;?\x1bX".as_slice(),
            b"\x1b]52;c;?\x18",
            b"\x1b]52;p;?\x07",
            b"\x1b]52;s0;?\x1b\\",
        ] {
            for byte in sequence {
                controls.advance(&mut screen, std::slice::from_ref(byte));
            }
            assert_eq!(screen.clipboard_reads.pending(), None, "{sequence:?}");
            assert!(screen.take_replies().is_empty(), "{sequence:?}");
        }
        // A newer query supersedes an undecided one, and a denial has no reply.
        controls.advance(&mut screen, b"\x1b]52;c;?\x07\x1b]52;;?\x07");
        let newer = screen.clipboard_reads.take_new().unwrap();
        assert_eq!(screen.clipboard_reads.answer(newer - 1, Some("old")), None);
        assert_eq!(screen.clipboard_reads.answer(newer, None), None);
        assert_eq!(screen.clipboard_reads.pending(), None);
        // A full reset ends an undecided query; a later approval has no reply.
        controls.advance(&mut screen, b"\x1b]52;c;?\x07");
        let reset = screen.clipboard_reads.take_new().unwrap();
        controls.advance(&mut screen, b"\x1bc");
        assert_eq!(screen.clipboard_reads.pending(), None);
        assert_eq!(screen.clipboard_reads.answer(reset, Some("late")), None);
        assert!(screen.take_replies().is_empty());
    }

    #[test]
    fn osc52_writes_larger_than_one_mebibyte_arrive_whole_across_pty_reads() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let text = "日本語 text\r\n".repeat(80_000);
        assert!(text.len() > 1 << 20);
        for end in [b"\x07".as_slice(), b"\x1b\\"] {
            let sequence = [
                b"\x1b]52;c;".as_slice(),
                STANDARD.encode(&text).as_bytes(),
                end,
            ]
            .concat();
            let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            // ConPTY reads are 16 KiB; also split between ESC and backslash.
            let (body, last) = sequence.split_at(sequence.len() - 1);
            for chunk in body.chunks(16384) {
                controls.advance(&mut screen, chunk);
                assert_eq!(screen.clipboard_write, None);
            }
            controls.advance(&mut screen, last);
            assert_eq!(screen.clipboard_write.as_deref(), Some(text.as_str()));
            assert!(screen.take_replies().is_empty());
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
        assert_eq!(screen.ghostty.native().history_rows(), 2);
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
        controls.advance(&mut screen, &MOUNT[..MOUNT.len() - 1]);
        assert_eq!(screen.ghostty.state(id), WebviewState::Unplaced);
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.ghostty.state(id), WebviewState::Visible);
    }

    #[test]
    fn rejected_terminators_can_start_the_other_control_string() {
        // DCS loses its reply when ESC starts OSC instead of terminating DCS.
        // The same OSC must also be discarded when ESC starts the next DCS.
        let output = b"\x1bP$qm\x1b]52;c;dGV4dA==\x1bP$qm\x1b\\";
        for split in 0..=output.len() {
            let mut screen = Screen::new(Size::new(10, 2).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            controls.advance(&mut screen, &output[..split]);
            controls.advance(&mut screen, &output[split..]);
            assert!(screen.clipboard_write.is_none(), "split {split}");
            assert_eq!(
                screen.take_replies(),
                [b"\x1bP1$r0m\x1b\\"],
                "split {split}"
            );
        }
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
