mod clipboard;
mod events;
mod graphics_png;
mod input;
mod snapshot;

#[cfg(test)]
mod graphics_conformance;

use super::{HISTORY_BYTES, HISTORY_LINES, check, hold::SYNCHRONIZED_OUTPUT_MODE};
use crate::{
    ClipboardBackend, Scroll, Size,
    clipboard::ClipboardCommand,
    inline_anchors::InlineTicket,
    webview_placement::{Command, MAX_APC_BYTES},
};
use anyhow::{Context, Result};
use ghostty_vt_rs_sys as vt;
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::c_void,
    ptr::{NonNull, from_ref, null, null_mut},
    slice,
    sync::Arc,
};

pub(crate) use events::NativeEvent;

const KITTY_IMAGE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Default)]
struct Effects {
    command: Cell<Option<Command>>,
    inline: Cell<Option<InlineTicket>>,
    render_held: Cell<bool>,
    win32_input: Cell<bool>,
    events: RefCell<Vec<NativeEvent>>,
    clipboard_write: Cell<Option<String>>,
    clipboard_backend: OnceCell<Arc<dyn ClipboardBackend>>,
    clipboard_command: RefCell<Option<ClipboardCommand>>,
    paste: RefCell<Option<clipboard::PasteSnapshot>>,
    cell_size: Cell<(u32, u32)>,
}

/// Owned terminal handle and callback storage. Its parent owns the pane lock.
pub(super) struct NativeTerminal {
    handle: NonNull<vt::TerminalImpl>,
    effects: NonNull<Effects>,
    encoders: input::Encoders,
    applied_cell_size: (u32, u32),
}

impl NativeTerminal {
    pub(super) fn new(size: Size) -> Result<Self> {
        graphics_png::install()?;
        let mut handle = null_mut();
        // SAFETY: Pass a live out pointer and use Ghostty's default allocator.
        check(
            unsafe { vt::ghostty_terminal_new(null(), &mut handle, size.cols, size.rows) },
            "create terminal",
        )?;
        let handle = NonNull::new(handle).context("libghostty-vt returned no terminal handle")?;
        let mut terminal = Self {
            handle,
            effects: NonNull::from(Box::leak(Box::new(Effects::default()))),
            encoders: input::Encoders::default(),
            applied_cell_size: (0, 0),
        };
        terminal.install_callbacks()?;
        terminal.configure();
        Ok(terminal)
    }

    pub(super) fn raw(&self) -> vt::Terminal {
        self.handle.as_ptr()
    }

    fn effects(&self) -> &Effects {
        // SAFETY: Drop reclaims this allocation after freeing the terminal.
        unsafe { self.effects.as_ref() }
    }

    fn install_callbacks(&mut self) -> Result<()> {
        // SAFETY: This handle owns its callback state. Ghostty borrows the
        // userdata and executes the callbacks synchronously on the caller's thread.
        unsafe {
            check(
                vt::ghostty_terminal_set(
                    self.raw(),
                    vt::TerminalOption::USERDATA,
                    self.effects.as_ptr().cast(),
                ),
                "set terminal callback state",
            )?;
            check(
                vt::ghostty_terminal_set(
                    self.raw(),
                    vt::TerminalOption::UNKNOWN_SEQUENCE,
                    unknown_sequence as *const c_void,
                ),
                "set APC callback",
            )?;
            check(
                vt::ghostty_terminal_set(
                    self.raw(),
                    vt::TerminalOption::RENDER_HOLD,
                    render_hold as *const c_void,
                ),
                "set synchronized output callback",
            )?;
        }
        self.install_event_callbacks()
    }

    // SAFETY: T must be the documented C input type for this option. This
    // helper is private to the typed setters below, which pass copied values.
    unsafe fn set<T>(&mut self, option: vt::TerminalOption::Type, value: &T) -> vt::Result::Type {
        unsafe { vt::ghostty_terminal_set(self.raw(), option, from_ref(value).cast()) }
    }

    fn configure(&mut self) {
        // SAFETY: Pass uint64_t for image storage, size_t for history, and
        // TerminalModeConfig for DEC modes.
        unsafe {
            self.set(
                vt::TerminalOption::KITTY_IMAGE_STORAGE_LIMIT,
                &KITTY_IMAGE_LIMIT_BYTES,
            );
            self.set(vt::TerminalOption::SCROLLBACK_MAX_BYTES, &HISTORY_BYTES);
            self.set(vt::TerminalOption::SCROLLBACK_MAX_LINES, &HISTORY_LINES);
            // Keep grapheme clustering and the existing Alt+key ESC prefix.
            for mode in [2027, 1036] {
                let mode = vt::TerminalModeConfig { mode, value: true };
                self.set(vt::TerminalOption::MODE_DEFAULT, &mode);
                self.set(vt::TerminalOption::MODE, &mode);
            }
        }
    }

    pub(super) fn set_colors(
        &mut self,
        palette: &[vt::ColorRgb; 256],
        foreground: vt::ColorRgb,
        background: vt::ColorRgb,
        cursor: Option<vt::ColorRgb>,
    ) {
        // SAFETY: Palette takes 256 ColorRgb values. The other options take
        // one value, and null restores the cursor's default color.
        unsafe {
            self.set(vt::TerminalOption::COLOR_PALETTE, palette);
            self.set(vt::TerminalOption::COLOR_FOREGROUND, &foreground);
            self.set(vt::TerminalOption::COLOR_BACKGROUND, &background);
            let cursor = cursor
                .as_ref()
                .map_or(null(), |value| from_ref(value).cast());
            vt::ghostty_terminal_set(self.raw(), vt::TerminalOption::COLOR_CURSOR, cursor);
        }
    }

    pub(super) fn set_default_cursor(&mut self, shape: vt::CursorStyle::Type, blinking: bool) {
        // SAFETY: The options copy a CursorStyle and a bool, respectively.
        unsafe {
            self.set(vt::TerminalOption::DEFAULT_CURSOR_STYLE, &shape);
            self.set(vt::TerminalOption::DEFAULT_CURSOR_BLINK, &blinking);
        }
    }

    pub(super) fn set_apc_limit(&mut self, bytes: usize) -> bool {
        self.effects().command.set(None);
        // SAFETY: The option copies a size_t.
        (unsafe { self.set(vt::TerminalOption::UNKNOWN_MAX_BYTES, &bytes) }) == vt::Result::SUCCESS
    }

    pub(super) fn clear_scrollback(&mut self) {
        // SAFETY: The option copies a size_t. Setting zero discards retained
        // history without interrupting any partial escape sequence.
        unsafe {
            self.set(vt::TerminalOption::SCROLLBACK_MAX_BYTES, &0usize);
            self.set(vt::TerminalOption::SCROLLBACK_MAX_BYTES, &HISTORY_BYTES);
        }
    }

    pub(super) fn scroll(&mut self, action: Scroll) {
        let mut viewport = vt::TerminalScrollViewport::default();
        viewport.tag = match action {
            #[cfg(test)]
            Scroll::Top => vt::TerminalScrollViewportTag::TOP,
            Scroll::Bottom => vt::TerminalScrollViewportTag::BOTTOM,
            Scroll::Row(row) => {
                viewport.value.row = row;
                vt::TerminalScrollViewportTag::ROW
            }
            Scroll::Prompts(prompts) => {
                viewport.value.delta_prompt = isize::from(prompts);
                vt::TerminalScrollViewportTag::DELTA_PROMPT
            }
            Scroll::Delta(lines) => {
                viewport.value.delta = (lines as isize).saturating_neg();
                vt::TerminalScrollViewportTag::DELTA
            }
        };
        // SAFETY: The tag and payload are constructed together and the
        // handle remains exclusively borrowed through viewport mutation.
        unsafe { vt::ghostty_terminal_scroll_viewport(self.raw(), viewport) };
    }

    pub(super) fn resize(&mut self, size: Size) -> Result<()> {
        let (cell_width, cell_height) = self.effects().cell_size.get();
        // SAFETY: This owner has exclusive access, including to the effects
        // used by Ghostty's synchronous callbacks and in-band size replies.
        check(
            unsafe {
                vt::ghostty_terminal_resize(
                    self.raw(),
                    size.cols,
                    size.rows,
                    cell_width,
                    cell_height,
                )
            },
            "resize terminal",
        )?;
        self.applied_cell_size = (cell_width, cell_height);
        Ok(())
    }

    pub(super) fn cell_size_changed(&self) -> bool {
        self.effects().cell_size.get() != self.applied_cell_size
    }

    pub(super) fn render_held(&self) -> bool {
        self.effects().render_held.get()
    }

    pub(super) fn release_render_hold(&mut self) {
        let mode = vt::TerminalModeConfig {
            mode: SYNCHRONIZED_OUTPUT_MODE,
            value: false,
        };
        // SAFETY: MODE copies TerminalModeConfig and does not invoke render_hold.
        unsafe { self.set(vt::TerminalOption::MODE, &mode) };
        self.effects().render_held.set(false);
    }

    pub(super) fn write(&mut self, data: &[u8]) {
        // SAFETY: The exclusive borrow serializes terminal changes. Ghostty
        // borrows exactly this slice for the duration of the call.
        unsafe { vt::ghostty_terminal_vt_write(self.raw(), data.as_ptr(), data.len()) };
        self.effects().command.set(None);
        self.effects().inline.set(None);
    }

    pub(super) fn write_until_apc<'input>(
        &mut self,
        data: &'input [u8],
        watch_inline: bool,
    ) -> Result<ApcWrite<'input>, ApcWriteError> {
        let mut boundaries = vt::TerminalBoundary::APC_START | vt::TerminalBoundary::APC_END;
        if watch_inline {
            boundaries |= vt::TerminalBoundary::OSC_END;
        }
        let (status, stop) = self.write_until(data, boundaries);
        ApcWrite::checked(
            data,
            status,
            stop,
            self.effects().command.take(),
            self.effects().inline.take(),
        )
    }

    pub(super) fn at_ground(&self) -> bool {
        let mut ground = false;
        // SAFETY: VT_GROUND writes a bool, and this does not change the stream.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::VT_GROUND,
                std::ptr::from_mut(&mut ground).cast(),
            )
        };
        status == vt::Result::SUCCESS && ground
    }

    fn write_until(
        &mut self,
        data: &[u8],
        boundaries: u32,
    ) -> (vt::Result::Type, vt::TerminalWriteStop) {
        self.effects().command.set(None);
        self.effects().inline.set(None);
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        // SAFETY: Input and size-initialized result storage are live for the
        // full call. The callback only records an owned command in Effects.
        let status = unsafe {
            vt::ghostty_terminal_vt_write_until(
                self.raw(),
                data.as_ptr(),
                data.len(),
                boundaries,
                &mut stop,
            )
        };
        (status, stop)
    }
}

impl Drop for NativeTerminal {
    fn drop(&mut self) {
        // SAFETY: This owner frees each resource once, keeping userdata alive
        // until the terminal can no longer invoke either callback.
        unsafe {
            vt::ghostty_terminal_free(self.raw());
            drop(Box::from_raw(self.effects.as_ptr()));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ApcWriteError {
    Rejected,
    InvalidProgress,
}

pub(super) enum ApcBoundary {
    None,
    Start,
    End(Option<Command>),
    InlineEnd {
        ticket: InlineTicket,
        needs_st: bool,
    },
}

pub(super) struct ApcWrite<'input> {
    pub(super) consumed: &'input [u8],
    pub(super) payload: &'input [u8],
    pub(super) boundary: ApcBoundary,
}

impl<'input> ApcWrite<'input> {
    fn checked(
        data: &'input [u8],
        status: vt::Result::Type,
        stop: vt::TerminalWriteStop,
        command: Option<Command>,
        inline: Option<InlineTicket>,
    ) -> Result<Self, ApcWriteError> {
        if status == vt::Result::INVALID_VALUE {
            // The C contract guarantees that no bytes were consumed.
            return Err(ApcWriteError::Rejected);
        }
        let consumed = data
            .get(..stop.consumed)
            .filter(|bytes| !bytes.is_empty())
            .ok_or(ApcWriteError::InvalidProgress)?;
        let (payload, boundary) = match (status, stop.reached) {
            (vt::Result::NO_VALUE, 0) if consumed.len() == data.len() => {
                (consumed, ApcBoundary::None)
            }
            (vt::Result::SUCCESS, vt::TerminalBoundary::APC_START) => {
                let start =
                    stop.introducer == vt::TerminalStringIntroducer::ESC && stop.byte == b'_';
                (
                    consumed,
                    if start {
                        ApcBoundary::Start
                    } else {
                        ApcBoundary::None
                    },
                )
            }
            (vt::Result::SUCCESS, vt::TerminalBoundary::APC_END) => {
                let (_, payload) = consumed
                    .split_last()
                    .ok_or(ApcWriteError::InvalidProgress)?;
                let command = match stop.end {
                    vt::TerminalStringEnd::ST_ESC => command,
                    _ => None,
                };
                (payload, ApcBoundary::End(command))
            }
            (vt::Result::SUCCESS, vt::TerminalBoundary::OSC_END) => {
                let boundary = match (inline, stop.end) {
                    (Some(ticket), vt::TerminalStringEnd::ST_ESC) => ApcBoundary::InlineEnd {
                        ticket,
                        needs_st: true,
                    },
                    (Some(ticket), vt::TerminalStringEnd::BEL) => ApcBoundary::InlineEnd {
                        ticket,
                        needs_st: false,
                    },
                    _ => ApcBoundary::None,
                };
                (consumed, boundary)
            }
            _ => return Err(ApcWriteError::InvalidProgress),
        };
        Ok(Self {
            consumed,
            payload,
            boundary,
        })
    }
}

const _: vt::TerminalUnknownSequenceFn = Some(unknown_sequence);
const _: vt::TerminalRenderHoldFn = Some(render_hold);

unsafe extern "C" fn unknown_sequence(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    sequence: *const vt::TerminalUnknownSequence,
) {
    // SAFETY: NativeTerminal retains Effects until after Ghostty is freed.
    // Ghostty borrows the tagged sequence and its content for this callback.
    let (Some(effects), Some(sequence)) =
        (unsafe { (userdata.cast::<Effects>().as_ref(), sequence.as_ref()) })
    else {
        return;
    };
    match sequence.tag {
        vt::TerminalUnknownSequenceTag::GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_APC => {
            // SAFETY: The tag identifies the initialized APC union member.
            let apc = unsafe { sequence.value.apc };
            effects
                .command
                .set(unsafe { parse_sequence(apc.content, apc.truncated, Command::parse) });
        }
        vt::TerminalUnknownSequenceTag::GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_OSC => {
            // SAFETY: The tag identifies the initialized OSC union member.
            let osc = unsafe { sequence.value.osc };
            effects.inline.set(unsafe {
                parse_sequence(osc.content, osc.truncated, InlineTicket::parse_osc)
            });
        }
        _ => (),
    }
}

unsafe fn parse_sequence<T>(
    content: vt::String,
    truncated: bool,
    parse: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
    if truncated || content.ptr.is_null() || content.len > MAX_APC_BYTES {
        return None;
    }
    // SAFETY: The caller is still in the unknown-sequence callback and the
    // parser receives only the bytes borrowed for the duration of that call.
    parse(unsafe { slice::from_raw_parts(content.ptr, content.len) })
}

unsafe extern "C" fn render_hold(_terminal: vt::Terminal, userdata: *mut c_void, held: bool) {
    // SAFETY: Ghostty supplies the live Effects allocation of this terminal.
    if let Some(effects) = unsafe { userdata.cast::<Effects>().as_ref() } {
        effects.render_held.set(held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_ground_state_tracks_a_split_control_sequence() {
        let mut terminal = NativeTerminal::new(Size::new(12, 4).unwrap()).unwrap();
        assert!(terminal.at_ground());
        terminal.write(b"\x1b[");
        assert!(!terminal.at_ground());
        terminal.write(b"?1");
        assert!(!terminal.at_ground());
        terminal.write(b"htext");
        assert!(terminal.at_ground());
    }

    #[test]
    fn checked_apc_distinguishes_rejection_from_invalid_progress() {
        let input = b"abc";
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        assert_eq!(
            ApcWrite::checked(input, vt::Result::INVALID_VALUE, stop, None, None).err(),
            Some(ApcWriteError::Rejected)
        );
        stop.reached = vt::TerminalBoundary::APC_END;
        for invalid in [0, input.len() + 1, usize::MAX] {
            stop.consumed = invalid;
            assert_eq!(
                ApcWrite::checked(input, vt::Result::SUCCESS, stop, None, None).err(),
                Some(ApcWriteError::InvalidProgress),
                "consumed {invalid} bytes"
            );
        }
        stop.consumed = input.len();
        for (status, reached) in [
            (vt::Result::SUCCESS, 0),
            (vt::Result::NO_VALUE, vt::TerminalBoundary::APC_START),
        ] {
            stop.reached = reached;
            assert_eq!(
                ApcWrite::checked(input, status, stop, None, None).err(),
                Some(ApcWriteError::InvalidProgress),
                "status {status}, reached {reached}"
            );
        }
    }

    #[test]
    fn checked_apc_requires_full_progress_without_a_boundary() {
        let input = b"abc";
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        stop.consumed = input.len() - 1;
        assert_eq!(
            ApcWrite::checked(input, vt::Result::NO_VALUE, stop, None, None).err(),
            Some(ApcWriteError::InvalidProgress)
        );
        stop.consumed = input.len();
        let report = ApcWrite::checked(input, vt::Result::NO_VALUE, stop, None, None).unwrap();
        assert_eq!(report.consumed, input);
        assert_eq!(report.payload, input);
        assert!(matches!(report.boundary, ApcBoundary::None));
    }

    #[test]
    fn checked_apc_recognizes_only_the_escape_apc_start() {
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        stop.reached = vt::TerminalBoundary::APC_START;
        stop.consumed = 1;
        for (introducer, byte, starts_apc) in [
            (vt::TerminalStringIntroducer::ESC, b'_', true),
            (vt::TerminalStringIntroducer::ESC, b'X', false),
            (vt::TerminalStringIntroducer::C1, 0x9f, false),
        ] {
            stop.introducer = introducer;
            stop.byte = byte;
            let input = [byte, b'a'];
            let report = ApcWrite::checked(&input, vt::Result::SUCCESS, stop, None, None).unwrap();
            assert_eq!(report.consumed, &[byte]);
            assert_eq!(report.payload, &[byte]);
            assert!(
                matches!(
                    (starts_apc, report.boundary),
                    (true, ApcBoundary::Start) | (false, ApcBoundary::None)
                ),
                "introducer {introducer}, byte {byte:#x}"
            );
        }
    }

    #[test]
    fn checked_apc_excludes_the_end_byte_and_only_forwards_a_command_at_escape_st() {
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        stop.reached = vt::TerminalBoundary::APC_END;
        let command = Some(Command::Unmount(None));
        for (end, prefix, input, forwards_command) in [
            (
                vt::TerminalStringEnd::ST_ESC,
                b"Ounmount\x1b",
                &b"Ounmount\x1b\\tail"[..],
                true,
            ),
            (
                vt::TerminalStringEnd::CANCELLED,
                b"Ounmount\x18",
                &b"Ounmount\x18tail"[..],
                false,
            ),
        ] {
            stop.end = end;
            stop.byte = prefix[prefix.len() - 1];
            stop.consumed = prefix.len();
            let report =
                ApcWrite::checked(input, vt::Result::SUCCESS, stop, command, None).unwrap();
            assert_eq!(report.consumed, prefix);
            assert_eq!(report.payload, b"Ounmount");
            assert!(
                matches!(
                    (forwards_command, report.boundary),
                    (true, ApcBoundary::End(Some(Command::Unmount(None))))
                        | (false, ApcBoundary::End(None))
                ),
                "end {end}"
            );
        }
    }

    #[test]
    fn checked_apc_distinguishes_osc_terminators_for_inline_anchors() {
        let ticket = InlineTicket::parse(b"0123456789abcdef0123456789abcdef").unwrap();
        let mut stop = vt::sized!(vt::TerminalWriteStop);
        stop.reached = vt::TerminalBoundary::OSC_END;
        stop.consumed = 1;
        for (end, byte, inline, expected_needs_st) in [
            (
                vt::TerminalStringEnd::ST_ESC,
                b'\x1b',
                Some(ticket),
                Some(true),
            ),
            (
                vt::TerminalStringEnd::BEL,
                b'\x07',
                Some(ticket),
                Some(false),
            ),
            (
                vt::TerminalStringEnd::CANCELLED,
                b'\x18',
                Some(ticket),
                None,
            ),
            (vt::TerminalStringEnd::BEL, b'\x07', None, None),
        ] {
            stop.end = end;
            stop.byte = byte;
            let input = [byte, b'a'];
            let report =
                ApcWrite::checked(&input, vt::Result::SUCCESS, stop, None, inline).unwrap();
            assert_eq!(report.consumed, &[byte]);
            assert_eq!(report.payload, &[byte]);
            match report.boundary {
                ApcBoundary::InlineEnd {
                    ticket: actual,
                    needs_st,
                } => {
                    assert_eq!(actual, ticket);
                    assert_eq!(Some(needs_st), expected_needs_st, "end {end}");
                }
                ApcBoundary::None => assert_eq!(expected_needs_st, None, "end {end}"),
                _ => panic!("unexpected OSC boundary for end {end}"),
            }
        }
    }

    #[test]
    fn miri_apc_callback_accepts_valid_and_rejects_invalid_content() {
        let effects = Effects::default();
        let userdata = from_ref(&effects).cast_mut().cast();
        let bytes = b"Ounmount";
        let mut apc = vt::TerminalUnknownStringSequence {
            truncated: false,
            content: vt::String {
                ptr: bytes.as_ptr(),
                len: bytes.len(),
            },
        };
        let invoke = |apc| {
            let sequence = vt::TerminalUnknownSequence {
                tag: vt::TerminalUnknownSequenceTag::GHOSTTY_TERMINAL_UNKNOWN_SEQUENCE_APC,
                value: vt::TerminalUnknownSequenceValue { apc },
            };
            // SAFETY: Effects and the tagged sequence remain live. The
            // callback skips oversized or null content before borrowing bytes.
            unsafe { unknown_sequence(null_mut(), userdata, &sequence) };
        };
        invoke(apc);
        assert!(matches!(
            effects.command.take(),
            Some(Command::Unmount(None))
        ));
        apc.truncated = true;
        invoke(apc);
        assert!(effects.command.take().is_none());
        apc.truncated = false;
        apc.content.len = MAX_APC_BYTES + 1;
        invoke(apc);
        assert!(effects.command.take().is_none());
        apc.content.len = bytes.len();
        apc.content.ptr = null();
        invoke(apc);
        assert!(effects.command.take().is_none());
    }
}
