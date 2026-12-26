mod clipboard;
mod color_scheme;
mod events;
mod graphics;
mod input;
mod snapshot;

#[cfg(test)]
mod color_reports;
#[cfg(test)]
mod graphics_conformance;

use crate::{CursorShape, Rgb, Scroll, render_state::RenderState, style::native_rgb};
use anyhow::{Result, ensure};
use libghostty_vt::{
    Error, Terminal,
    color::Palette,
    effect::{OnRenderHold, OnUnknownSequence, UnknownSequence},
    mode::{Kind, Mode},
    sys::{PNG_DECODER, RustPngDecoder},
    terminal::{Boundary, CursorStyle, ScrollViewport, StringEnd, StringIntroducer, WriteStop},
};
use std::sync::{Arc, OnceLock};

pub use events::{NativeEvent, SemanticPrompt};
pub use graphics::KittyGraphicsOptions;
pub use snapshot::{SnapshotCell, TextSnapshot, TextSnapshotRow};

pub const HISTORY_LINES: usize = laztty_terminal_api::DEFAULT_HISTORY_LINES as usize;

#[derive(Default)]
struct Effects {
    apc: Option<Vec<u8>>,
    osc: Option<Vec<u8>>,
    capture_limit: usize,
    capture_boundaries: Option<Boundary>,
    render_held: bool,
    win32_input: bool,
    events: Vec<NativeEvent>,
    last_notification: Option<std::time::Instant>,
    clipboard_write: Option<String>,
    clipboard_backend: Option<Arc<dyn crate::ClipboardBackend>>,
    clipboard_command: Option<crate::ClipboardCommand>,
    paste: Option<clipboard::PasteSnapshot>,
    cell_size: (u32, u32),
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum FailInstallCallbacks {
    BeforeRegister,
    AfterRegister,
}

/// A thread-affine terminal and the resources used to render and encode input.
pub struct NativeTerminal {
    pub(crate) render: RenderState,
    encoders: input::Encoders,
    applied_cell_size: (u32, u32),
    pub(crate) plain_cell: Option<crate::PackedCell>,
    pub(crate) word_separators: Option<Vec<char>>,
    pub(crate) inner: Terminal<'static>,
    #[cfg(test)]
    fail_next_install_callbacks: Option<FailInstallCallbacks>,
}

impl NativeTerminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self> {
        check_dimensions(cols, rows)?;
        static PNG: RustPngDecoder = RustPngDecoder::new();
        static INSTALLED: OnceLock<Result<(), Error>> = OnceLock::new();
        (*INSTALLED.get_or_init(|| PNG_DECODER.install(&PNG)))?;
        let mut terminal = Self {
            plain_cell: None,
            word_separators: None,
            render: RenderState::new()?,
            encoders: input::Encoders::default(),
            applied_cell_size: (0, 0),
            inner: Terminal::new(cols, rows)?,
            #[cfg(test)]
            fail_next_install_callbacks: None,
        };
        terminal.plain_cell = terminal
            .grid_ref(crate::GridSpace::Active, 0, 0)
            .and_then(|grid| grid.packed_cell());
        terminal.install_callbacks(Effects::default(), false, false)?;
        terminal.set_kitty_graphics_options(KittyGraphicsOptions::default())?;
        terminal.inner.set_scrollback_max_bytes(Some(usize::MAX))?;
        terminal
            .inner
            .set_scrollback_max_lines(Some(HISTORY_LINES))?;
        // Keep grapheme clustering and the Alt+key ESC prefix after a reset.
        for id in [2027, 1036] {
            let mode = Mode::new(id, Kind::Dec);
            terminal
                .inner
                .set_default_mode(mode, true)?
                .set_mode(mode, true)?;
        }
        Ok(terminal)
    }

    fn effects(&self) -> &Effects {
        self.inner
            .effect_handler()
            .expect("laztty terminal effects")
    }

    fn effects_mut(&mut self) -> &mut Effects {
        self.inner
            .effect_handler_mut()
            .expect("laztty terminal effects")
    }

    fn install_callbacks(&mut self, state: Effects, read: bool, write: bool) -> Result<()> {
        #[cfg(test)]
        let fail = self.fail_next_install_callbacks.take();
        #[cfg(test)]
        if matches!(fail, Some(FailInstallCallbacks::BeforeRegister)) {
            anyhow::bail!("injected install_callbacks failure before register");
        }
        let mut effects = self
            .inner
            .register_effects(state)?
            .with_on_unknown_sequence()?
            .with_on_render_hold()?
            .with_on_pty_write()?
            .with_on_title_changed()?
            .with_on_pwd_changed()?
            .with_on_program_status()?
            .with_on_progress_report()?
            .with_on_semantic_prompt()?
            .with_on_reset()?
            .with_on_desktop_notification()?
            .with_on_bell()?
            .with_on_size()?
            .with_on_color_scheme()?;
        #[cfg(test)]
        if matches!(fail, Some(FailInstallCallbacks::AfterRegister)) {
            anyhow::bail!("injected install_callbacks failure after register");
        }
        if read {
            effects = effects.with_on_clipboard_read()?;
        }
        if write {
            effects.with_on_clipboard_write()?;
        }
        Ok(())
    }

    pub fn set_colors(
        &mut self,
        palette: &[Rgb; 256],
        foreground: Rgb,
        background: Rgb,
        cursor: Option<Rgb>,
    ) {
        let _ = self
            .inner
            .set_default_color_palette(Some(Palette(palette.map(native_rgb))));
        let _ = self
            .inner
            .set_default_fg_color(Some(native_rgb(foreground)));
        let _ = self
            .inner
            .set_default_bg_color(Some(native_rgb(background)));
        let _ = self.inner.set_default_cursor_color(cursor.map(native_rgb));
    }

    pub fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool) {
        let shape = match shape {
            CursorShape::Block => CursorStyle::Block,
            CursorShape::Beam => CursorStyle::Bar,
            CursorShape::Underline => CursorStyle::Underline,
        };
        let _ = self.inner.set_default_cursor_style(Some(shape));
        let _ = self.inner.set_default_cursor_blink(Some(blinking));
    }

    pub fn set_text_sizing(&mut self, enabled: bool) {
        self.inner.set_text_sizing(enabled);
    }

    pub fn used_text_sizing(&self) -> bool {
        self.inner.used_text_sizing()
    }

    pub fn set_apc_limit(&mut self, bytes: usize) -> bool {
        if self.inner.set_unknown_max_bytes(bytes).is_err() {
            return false;
        }
        self.effects_mut().capture_limit = bytes;
        true
    }

    pub fn set_terminal_settings(
        &mut self,
        settings: &laztty_terminal_api::TerminalSettings,
    ) -> Result<()> {
        settings.validate()?;
        self.inner
            .set_scrollback_max_lines(Some(settings.history_lines as usize))?;
        self.word_separators = settings
            .word_separators
            .as_ref()
            .map(|text| text.chars().collect());
        Ok(())
    }

    pub fn clear_scrollback(&mut self) {
        let _ = self.inner.set_scrollback_max_bytes(Some(0));
        let _ = self.inner.set_scrollback_max_bytes(Some(usize::MAX));
    }

    pub fn scroll(&mut self, action: Scroll) {
        let scroll = match action {
            Scroll::Top => ScrollViewport::Top,
            Scroll::Bottom => ScrollViewport::Bottom,
            Scroll::Row(row) => ScrollViewport::Row(row),
            Scroll::Prompts(prompts) => ScrollViewport::DeltaPrompt(isize::from(prompts)),
            Scroll::Delta(lines) => ScrollViewport::Delta((lines as isize).saturating_neg()),
        };
        let _ = self.inner.scroll_viewport(scroll);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        check_dimensions(cols, rows)?;
        let (cell_width, cell_height) = self.effects().cell_size;
        self.inner.resize(cols, rows, cell_width, cell_height)?;
        self.applied_cell_size = (cell_width, cell_height);
        Ok(())
    }

    pub fn cell_size_changed(&self) -> bool {
        self.effects().cell_size != self.applied_cell_size
    }

    pub fn render_held(&self) -> bool {
        self.effects().render_held
    }

    pub fn release_render_hold(&mut self) {
        let _ = self.inner.set_mode(Mode::SYNC_OUTPUT, false);
        self.effects_mut().render_held = false;
    }

    pub fn write(&mut self, data: &[u8]) {
        self.inner.vt_write(data);
    }

    pub fn write_until_apc<'input>(
        &mut self,
        data: &'input [u8],
        watch_inline: bool,
    ) -> Result<ApcWrite<'input>, ApcWriteError> {
        let mut boundaries = Boundary::APC_START | Boundary::APC_END;
        if watch_inline {
            boundaries |= Boundary::OSC_END;
        }
        self.effects_mut().capture_boundaries = Some(boundaries);
        let stop = self
            .inner
            .vt_write_until(data, boundaries)
            .map(|stop| stop.map(Stop::from));
        let effects = self.effects_mut();
        effects.capture_boundaries = None;
        ApcWrite::checked(data, stop, effects.apc.take(), effects.osc.take())
    }

    pub fn at_ground(&self) -> bool {
        self.inner.is_vt_ground().unwrap_or(false)
    }
}

fn check_dimensions(cols: u16, rows: u16) -> Result<()> {
    ensure!(
        (2..=32767).contains(&cols) && (1..=32767).contains(&rows),
        "invalid terminal dimensions {cols}x{rows}"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApcWriteError {
    #[error("APC write was rejected")]
    Rejected,
    #[error("APC write made invalid progress")]
    InvalidProgress,
}

pub enum ApcBoundary {
    None,
    Start,
    End(Option<Vec<u8>>),
    OscEnd { content: Vec<u8>, needs_st: bool },
}

pub struct ApcWrite<'input> {
    pub consumed: &'input [u8],
    pub payload: &'input [u8],
    pub boundary: ApcBoundary,
}

struct Stop {
    consumed: usize,
    reached: Boundary,
    introducer: Option<StringIntroducer>,
    end: Option<StringEnd>,
    byte: Option<u8>,
}

impl From<WriteStop> for Stop {
    fn from(stop: WriteStop) -> Self {
        Self {
            consumed: stop.consumed,
            reached: stop.reached,
            introducer: stop.introducer,
            end: stop.end,
            byte: stop.byte,
        }
    }
}

impl<'input> ApcWrite<'input> {
    fn checked(
        data: &'input [u8],
        stop: Result<Option<Stop>, Error>,
        apc: Option<Vec<u8>>,
        osc: Option<Vec<u8>>,
    ) -> Result<Self, ApcWriteError> {
        let stop = match stop {
            Err(Error::InvalidValue) => return Err(ApcWriteError::Rejected),
            Err(_) => return Err(ApcWriteError::InvalidProgress),
            Ok(stop) => stop,
        };
        let count = stop.as_ref().map_or(data.len(), |stop| stop.consumed);
        let consumed = data
            .get(..count)
            .filter(|bytes| !bytes.is_empty())
            .ok_or(ApcWriteError::InvalidProgress)?;
        let (payload, boundary) = match stop {
            None => (consumed, ApcBoundary::None),
            Some(stop) if stop.reached == Boundary::APC_START => (
                consumed,
                if stop.introducer == Some(StringIntroducer::Esc) && stop.byte == Some(b'_') {
                    ApcBoundary::Start
                } else {
                    ApcBoundary::None
                },
            ),
            Some(stop) if stop.reached == Boundary::APC_END => (
                &consumed[..consumed.len() - 1],
                ApcBoundary::End(if stop.end == Some(StringEnd::StEsc) {
                    apc
                } else {
                    None
                }),
            ),
            Some(stop) if stop.reached == Boundary::OSC_END => {
                let boundary = match (osc, stop.end) {
                    (Some(content), Some(StringEnd::StEsc)) => ApcBoundary::OscEnd {
                        content,
                        needs_st: true,
                    },
                    (Some(content), Some(StringEnd::Bel)) => ApcBoundary::OscEnd {
                        content,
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

impl OnUnknownSequence for Effects {
    fn on_unknown_sequence<'t>(&mut self, _: &'t Terminal<'_>, sequence: UnknownSequence<'t>) {
        match sequence {
            UnknownSequence::Apc {
                content,
                truncated: false,
                ..
            } if self
                .capture_boundaries
                .is_some_and(|boundaries| boundaries.contains(Boundary::APC_END))
                && content.len() <= self.capture_limit =>
            {
                self.apc = Some(content.to_vec());
            }
            UnknownSequence::Osc {
                content,
                truncated: false,
                ..
            } if self
                .capture_boundaries
                .is_some_and(|boundaries| boundaries.contains(Boundary::OSC_END))
                && content.len() <= self.capture_limit =>
            {
                self.osc = Some(content.to_vec());
            }
            _ => {}
        }
    }
}

impl OnRenderHold for Effects {
    fn on_render_hold(&mut self, _: &Terminal<'_>, held: bool) {
        self.render_held = held;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(reached: Boundary, consumed: usize) -> Stop {
        Stop {
            consumed,
            reached,
            introducer: None,
            end: None,
            byte: None,
        }
    }

    #[test]
    fn checked_apc_distinguishes_rejection_from_invalid_progress() {
        let data = b"abc";
        assert_eq!(
            ApcWrite::checked(data, Err(Error::InvalidValue), None, None).err(),
            Some(ApcWriteError::Rejected)
        );
        for count in [0, data.len() + 1, usize::MAX] {
            assert_eq!(
                ApcWrite::checked(data, Ok(Some(stop(Boundary::APC_END, count))), None, None).err(),
                Some(ApcWriteError::InvalidProgress),
            );
        }
        for unknown in [Boundary::empty(), Boundary::DCS_END] {
            assert_eq!(
                ApcWrite::checked(data, Ok(Some(stop(unknown, 1))), None, None).err(),
                Some(ApcWriteError::InvalidProgress),
            );
        }
        let report = ApcWrite::checked(data, Ok(None), None, None).unwrap();
        assert_eq!(report.consumed, data);
        assert_eq!(report.payload, data);
        assert!(matches!(report.boundary, ApcBoundary::None));
    }

    #[test]
    fn checked_apc_recognizes_only_the_escape_apc_start() {
        for (introducer, byte, starts_apc) in [
            (StringIntroducer::Esc, b'_', true),
            (StringIntroducer::Esc, b'X', false),
            (StringIntroducer::C1, b'_', false),
        ] {
            let data = [byte, b't'];
            let stop = Stop {
                introducer: Some(introducer),
                byte: Some(byte),
                ..stop(Boundary::APC_START, 1)
            };
            let report = ApcWrite::checked(&data, Ok(Some(stop)), None, None).unwrap();
            assert_eq!(report.consumed, &data[..1]);
            assert_eq!(report.payload, report.consumed);
            assert_eq!(matches!(report.boundary, ApcBoundary::Start), starts_apc);
        }
    }

    #[test]
    fn checked_apc_does_not_forward_cancelled_apc_or_osc() {
        for (byte, end) in [(b'', StringEnd::StEsc), (b'', StringEnd::Cancelled)] {
            let data = [b'q', byte, b't'];
            let stop = Stop {
                end: Some(end),
                ..stop(Boundary::APC_END, 2)
            };
            let report = ApcWrite::checked(&data, Ok(Some(stop)), Some(vec![b'q']), None).unwrap();
            assert_eq!(report.consumed, &data[..2]);
            assert_eq!(report.payload, b"q");
            let ApcBoundary::End(content) = report.boundary else {
                panic!("expected APC end");
            };
            assert_eq!(content.is_some(), end == StringEnd::StEsc);
        }
        for (end, needs_st) in [
            (StringEnd::StEsc, Some(true)),
            (StringEnd::Bel, Some(false)),
            (StringEnd::Cancelled, None),
        ] {
            let stop = Stop {
                end: Some(end),
                ..stop(Boundary::OSC_END, 1)
            };
            let report = ApcWrite::checked(b";", Ok(Some(stop)), None, Some(vec![b'q'])).unwrap();
            let actual = match report.boundary {
                ApcBoundary::OscEnd { content, needs_st } => {
                    assert_eq!(content, b"q");
                    Some(needs_st)
                }
                ApcBoundary::None => None,
                _ => panic!("unexpected OSC boundary"),
            };
            assert_eq!(actual, needs_st);
        }
    }

    #[test]
    fn native_ground_state_tracks_a_split_control_sequence() {
        let mut terminal = NativeTerminal::new(12, 4).unwrap();
        assert!(terminal.at_ground());
        terminal.write(b"[");
        assert!(!terminal.at_ground());
        terminal.write(b"?1");
        assert!(!terminal.at_ground());
        terminal.write(b"htext");
        assert!(terminal.at_ground());
    }
}
