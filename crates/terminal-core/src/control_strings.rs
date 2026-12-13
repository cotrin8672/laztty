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

mod resume;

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
    resume: resume::Capture,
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
    fn advance_vt(&mut self, screen: &mut Screen, mut data: &[u8]) -> bool {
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
            let outcome = screen
                .ghostty
                .write_clipboard_terminator(command, terminator);
            if let Some(error) = outcome.error {
                tracing::warn!("laztty-core: clipboard callback toggle failed: {error:#}");
            }
            if let Some(text) = outcome.write {
                screen.clipboard_write = Some(text);
            }
            screen.collect_native_events();
            return;
        }
        if let OscEffect::ClipboardRead = effect {
            // Ghostty completes the OSC without a read handler. The pane keeps
            // an owned query instead of replying inside the borrowed callback.
            let replies_before = screen.pty_replies.len();
            let outcome = screen
                .ghostty
                .write_clipboard_terminator(ClipboardCommand::LegacyRead, terminator);
            screen.collect_native_events();
            if let Some(error) = outcome.error {
                tracing::warn!("laztty-core: clipboard read callback toggle failed: {error:#}");
                // If disabling Ghostty's read callback failed while a backend
                // was installed, discard any synchronous denial reply emitted
                // during terminator processing before queueing the legacy query.
                screen.pty_replies.truncate(replies_before);
            }
            // Always enqueue the legacy OSC 52 query so the application still
            // receives a reply even if toggling Ghostty's read callback failed.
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
mod tests;
