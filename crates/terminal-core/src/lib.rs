//! A shell attached to a native pseudoterminal and a Ghostty VT grid.
#![deny(unsafe_code)]
mod clipboard;
mod control_strings;
mod copy_mode;
#[doc(hidden)]
pub mod diag;
mod directory;
mod fractional_scroll;
mod frame;
mod ghostty;
mod inline_anchors;
mod input;
#[cfg(windows)]
mod interrupt;
mod kitty_drop;
#[cfg(windows)]
mod launcher;
mod links;
mod multiple_cursors;
pub use multiple_cursors::{ExtraCursor, MAX_EXTRA_CURSORS};
mod program_status;
mod progress;
mod user_vars;
pub use progress::{ProgressState, TerminalProgress};
pub use user_vars::UserVars;
mod search;
mod selection;
mod webview_placement;
mod worker;
pub use clipboard::{ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat};
pub use copy_mode::{CopyCommand, CopyMotion};
pub use search::{HistorySearch, MatchType};
pub use worker::{ClipboardReadRequest, lock_or_recover, read_or_recover, write_or_recover};

pub use frame::*;
pub use inline_anchors::InlineAnchor;
pub use input::{
    Key, KeyAction, KeyDispatch, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton,
    MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent,
};
pub use kitty_drop::{KittyDropPosition, KittyDropStatus};
pub use laztty_ghostty::KittyGraphicsOptions;
pub use selection::SelectionKind;
#[cfg(feature = "apc-fuzzing")]
#[doc(hidden)]
pub use webview_placement::check_apc_stream;
pub use webview_placement::{WebviewChange, WebviewPlacement, WebviewState};

pub use kitty_drop::{DndBytes, DndEvent, DndInput, DndKey, KittyDndPort};

use anyhow::{Context, Result, anyhow, ensure};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

#[derive(Clone, Copy)]
struct Size {
    cols: u16,
    rows: u16,
}
impl Size {
    fn new(cols: u16, rows: u16) -> Result<Self> {
        ensure!(
            (2..=32767).contains(&cols) && (1..=32767).contains(&rows),
            "invalid terminal dimensions {cols}x{rows}"
        );
        Ok(Self { cols, rows })
    }
    fn pty(self) -> PtySize {
        PtySize {
            cols: self.cols,
            rows: self.rows,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}
pub(crate) use laztty_ghostty::Scroll;

struct Screen {
    revision: u64,
    last_search: (String, MatchType),
    cursor_foreground: Option<Rgb>,
    cursor_border: Option<Rgb>,
    configured_colors: frame::ConfiguredColors,
    ghostty: ghostty::Terminal,
    title: String,
    directory: directory::Directory,
    user_vars: std::sync::Arc<UserVars>,
    scroll_fraction: f64,
    pty_replies: Vec<Vec<u8>>,
    kitty_drop: kitty_drop::KittyDrop,
    multiple_cursors: multiple_cursors::MultipleCursors,
    clipboard_write: Option<String>,
    clipboard_reads: clipboard::LegacyReads,
    command_running: [bool; 2],
    shell_events: Vec<ShellEvent>,
    program_status: program_status::ProgramStatuses,
    progress: Option<TerminalProgress>,
}

impl Screen {
    fn new(size: Size) -> Result<Self> {
        Ok(Self {
            revision: 0,
            last_search: Default::default(),
            cursor_foreground: None,
            cursor_border: None,
            configured_colors: Default::default(),
            ghostty: ghostty::Terminal::new(size)?,
            title: String::new(),
            directory: Default::default(),
            user_vars: Default::default(),
            scroll_fraction: 0.0,
            pty_replies: Vec::new(),
            kitty_drop: Default::default(),
            multiple_cursors: Default::default(),
            clipboard_write: None,
            clipboard_reads: Default::default(),
            command_running: [false; 2],
            shell_events: Vec::new(),
            program_status: Default::default(),
            progress: None,
        })
    }

    fn apply_ghostty_colors(&mut self) {
        self.ghostty.set_colors(&self.configured_colors);
    }

    fn observe_render_hold(&mut self) {
        let frame = if self.ghostty.needs_hold_frame() {
            self.collect_native_events();
            self.capture_attached_hold_frames();
            self.ghostty.frame_with_overscan(self, true, true)
        } else {
            None
        };
        self.ghostty.observe_hold(frame);
    }

    fn collect_native_events(&mut self) {
        self.collect_native_events_for_directory(None);
    }

    fn collect_native_events_for_directory(&mut self, report: Option<directory::DirectoryReport>) {
        for event in self.ghostty.take_events() {
            self.apply_native_event(event, report);
        }
    }

    fn apply_native_event(
        &mut self,
        event: ghostty::NativeEvent,
        directory_report: Option<directory::DirectoryReport>,
    ) {
        use ghostty::{NativeEvent, SemanticPrompt};
        match event {
            NativeEvent::Title(title) => {
                self.directory.title(&title);
                self.title = title;
            }
            NativeEvent::Reset => {
                self.title.clear();
                self.command_running = [false; 2];
                self.multiple_cursors.reset();
            }
            NativeEvent::Directory(value) => {
                if let Some(report) = directory_report {
                    self.directory.report(report, &value);
                }
            }
            NativeEvent::PtyWrite(bytes) => self.pty_replies.push(bytes),
            NativeEvent::ProgramStatus(report) => self.program_status.report(report),
            NativeEvent::Progress(report) => self.update_progress(report),
            NativeEvent::SemanticPrompt(prompt) => {
                let running =
                    &mut self.command_running[usize::from(self.ghostty.native().alternate())];
                match prompt {
                    SemanticPrompt::PrimaryPrompt => *running = false,
                    SemanticPrompt::OutputStart => *running = true,
                    SemanticPrompt::CommandEnd(exit_code) => {
                        // Nushell can report the previous exit code when it cancels input.
                        if std::mem::take(running)
                            && let Some(exit_code) = exit_code
                        {
                            self.shell_events
                                .push(ShellEvent::CommandFinished { exit_code });
                        }
                    }
                }
            }
            NativeEvent::Bell => {}
        }
    }

    fn take_replies(&mut self) -> Vec<Vec<u8>> {
        self.collect_native_events();
        std::mem::take(&mut self.pty_replies)
    }

    #[cfg(test)]
    fn handle_events(&mut self, writer: &mpsc::Sender<Vec<u8>>) {
        for reply in self.take_replies() {
            let _ = writer.send(reply);
        }
    }

    #[cfg(test)]
    fn write_output(&mut self, bytes: &[u8]) {
        // Most model tests give complete sequences. Tests that feed split
        // reads use one ControlStrings instance across the whole stream.
        control_strings::ControlStrings::default().advance(self, bytes);
        self.revision = self.revision.wrapping_add(1);
        self.collect_native_events();
    }
}

struct Shared {
    display: Mutex<Arc<worker::Display>>,
    pointer: Mutex<Option<(u16, i32)>>,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
    pending: AtomicBool,
    output_interval_ns: AtomicU32,
    input_revision: AtomicU64,
    ended: AtomicBool,
}
impl Shared {
    fn dirty(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            (self.notify)(TerminalEvent::Output);
        }
    }
}

type Master = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;
pub struct TerminalSession {
    #[cfg(windows)]
    interrupt: Option<Arc<interrupt::InterruptWatch>>,
    shared: Arc<Shared>,
    worker: Arc<worker::Worker>,
    master: Master,
    writer: mpsc::Sender<Vec<u8>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
}

/// Events emitted from the PTY output thread.
pub enum TerminalEvent {
    Output,
    /// UTF-8 text from OSC 52. Empty text clears the system clipboard.
    ClipboardWrite(String),
    /// An OSC 52 query of the standard clipboard. Dropping the request
    /// releases it without a reply; a later query supersedes it.
    ClipboardRead(ClipboardReadRequest),
    /// OSC 72 drag and drop for the GUI attachment owner (0 for a direct window).
    KittyDnd {
        owner: u64,
        event: DndEvent,
    },
    Shell(ShellEvent),
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEvent {
    /// An accepted OSC 1337 SetUserVar, including assignments of the same value.
    UserVarSet { name: String, value: String },
    /// A reported OSC 133 exit code after the shell started command output.
    CommandFinished { exit_code: i32 },
}

pub struct TerminalHooks<F> {
    pub notify: F,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    pub kitty_graphics: KittyGraphicsOptions,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorOutput {
    #[default]
    Auto,
    Always,
    Never,
}

enum ChildEnvironment<'a> {
    Overrides(&'a [(&'a str, Option<&'a str>)]),
    Launcher(&'a [(String, String)]),
}

impl TerminalSession {
    pub fn spawn(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_color(argv, cols, rows, ColorOutput::Auto, wake)
    }

    pub fn spawn_with_color(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        color_output: ColorOutput,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_hooks(
            argv,
            (cols, rows),
            (0, 0),
            color_output,
            &std::env::current_dir()?,
            &[],
            TerminalHooks {
                notify: move |event| {
                    if let TerminalEvent::Output = event {
                        wake();
                    }
                },
                clipboard: None,
                kitty_graphics: KittyGraphicsOptions::default(),
            },
        )
    }

    pub fn spawn_with_hooks(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(&str, Option<&str>)],
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        Self::spawn_child(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            ChildEnvironment::Overrides(env),
            hooks,
        )
    }

    /// Create a PTY from the connecting launcher's full environment. A long-lived
    /// server may have started from a different console, PATH or virtual environment.
    pub fn spawn_from_launcher(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(String, String)],
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        Self::spawn_child(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            ChildEnvironment::Launcher(env),
            hooks,
        )
    }

    fn spawn_child(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: ChildEnvironment<'_>,
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        let (program, args) = argv.split_first().context("missing shell executable")?;
        let size = Size::new(grid.0, grid.1)?;
        let pair = native_pty_system()
            .openpty(size.pty())
            .context("open pseudoterminal")?;
        #[cfg(windows)]
        let text_sizing = bundled_conpty_loaded();
        let clipboard = hooks.clipboard.filter(|backend| backend.supports_kitty());
        let mut reader = pair.master.try_clone_reader()?;
        let mut output = pair.master.take_writer()?;
        #[cfg(windows)]
        let image = match env {
            ChildEnvironment::Launcher(entries) => launcher::image(program, cwd, entries)?,
            ChildEnvironment::Overrides(_) => std::path::PathBuf::from(program),
        };
        #[cfg(not(windows))]
        let image = program;
        let mut command = CommandBuilder::new(image);
        command.args(args);
        match env {
            ChildEnvironment::Launcher(environment) => {
                command.env_clear();
                for (key, value) in environment {
                    ensure!(
                        !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
                        "invalid launcher environment entry"
                    );
                    command.env(key, value);
                }
            }
            ChildEnvironment::Overrides(_) => {
                // portable-pty rebuilds Windows PATH from the registry. Preserve
                // the PATH supplied by the launcher, including virtual environments.
                #[cfg(windows)]
                match std::env::var_os("PATH") {
                    Some(path) => command.env("Path", path),
                    None => command.env_remove("Path"),
                }
            }
        }
        let dumb_launcher = command
            .get_env("TERM")
            .is_some_and(|term| term.eq_ignore_ascii_case("dumb"));
        match color_output {
            ColorOutput::Always => command.env_remove("NO_COLOR"),
            ColorOutput::Auto if dumb_launcher => command.env_remove("NO_COLOR"),
            ColorOutput::Never => command.env("NO_COLOR", "1"),
            ColorOutput::Auto => (),
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let ChildEnvironment::Overrides(overrides) = env {
            for &(name, value) in overrides {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                }
            }
        }
        command.cwd(cwd);
        let (writer, writes) = mpsc::channel::<Vec<u8>>();
        // Keep PTY reads bounded even while input or a redraw takes priority.
        let (reads, input) = crossbeam_channel::bounded(2);
        let (worker, shared) = worker::start(
            move || {
                let mut screen = Screen::new(size)?;
                #[cfg(windows)]
                screen.ghostty.set_text_sizing(text_sizing);
                if hooks.kitty_graphics != KittyGraphicsOptions::default() {
                    screen
                        .ghostty
                        .set_kitty_graphics_options(hooks.kitty_graphics)?;
                }
                screen.ghostty.set_cell_size(cell_size.0, cell_size.1);
                if screen.ghostty.native().cell_size_changed() {
                    screen.ghostty.resize(size)?;
                }
                if let Some(clipboard) = clipboard {
                    screen.ghostty.install_clipboard(clipboard)?;
                }
                Ok(screen)
            },
            Box::new(hooks.notify),
            input,
            writer.clone(),
        )?;
        let mut child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("launch {program}"))?;
        drop(pair.slave);
        let killer = Mutex::new(Some(child.clone_killer()));
        #[cfg(windows)]
        let interrupt = child
            .process_id()
            .map(interrupt::InterruptWatch::new)
            .transpose()?
            .map(Arc::new);
        let master = Arc::new(Mutex::new(Some(pair.master)));
        #[cfg(windows)]
        let input_watch = interrupt.clone();
        thread::spawn(move || {
            for bytes in writes {
                #[cfg(windows)]
                if bytes.contains(&3)
                    && let Some(watch) = &input_watch
                {
                    watch.prepare();
                }
                diag::WRITER_WRITING.store(true, Ordering::Relaxed);
                let failed = output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .is_err();
                diag::WRITER_WRITING.store(false, Ordering::Relaxed);
                diag::wrote(&bytes);
                if failed {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                diag::READER_READING.store(true, Ordering::Relaxed);
                let result = reader.read(&mut buf);
                diag::READER_READING.store(false, Ordering::Relaxed);
                match result {
                    Ok(0) => break,
                    Ok(n) => {
                        diag::read(&buf[..n]);
                        diag::READER_SENDING.store(true, Ordering::Relaxed);
                        let sent = reads.send(buf[..n].to_vec());
                        diag::READER_SENDING.store(false, Ordering::Relaxed);
                        if sent.is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        let child_master = master.clone();
        #[cfg(windows)]
        let exit_watch = interrupt.clone();
        thread::spawn(move || {
            let _status = child.wait();
            #[cfg(windows)]
            if let (Some(watch), Ok(status)) = (exit_watch, _status) {
                watch.wait_after_exit(status.exit_code());
            }
            // Closing ConPTY flushes its final output and unblocks the reader.
            let finished = worker::lock_or_recover(&child_master).take();
            drop(finished);
        });
        Ok(Self {
            #[cfg(windows)]
            interrupt,
            shared,
            worker: Arc::new(worker),
            master,
            writer,
            killer,
        })
    }

    pub fn program_status_summary(&self) -> Option<String> {
        self.latest_display().program_status.clone()
    }

    pub fn user_vars(&self) -> std::sync::Arc<UserVars> {
        self.latest_display().frame.user_vars.clone()
    }

    /// Allow the next notification even when a hidden pane wasn't drawn.
    pub fn acknowledge_redraw(&self) {
        self.shared.pending.store(false, Ordering::Release);
    }

    /// Consume and return whether this session queued a redraw since the last check.
    pub fn take_redraw(&self) -> bool {
        self.shared.pending.swap(false, Ordering::AcqRel)
    }

    /// Limit notifications during continuous PTY output to the host display's refresh rate.
    /// Consumers without a display continue receiving changes immediately.
    pub fn set_output_refresh_rate(&self, hz: u32) {
        self.shared.output_interval_ns.store(
            1_000_000_000u32.checked_div(hz).unwrap_or(0),
            Ordering::Relaxed,
        );
    }

    #[cfg(windows)]
    pub fn running_program(&self, candidates: &[&str]) -> Option<String> {
        self.interrupt.as_ref()?.running_program(candidates)
    }
    pub fn set_default_colors(&self, foreground: Option<Rgb>, background: Option<Rgb>) {
        self.worker.update(true, move |screen| {
            screen.configured_colors.foreground = foreground;
            screen.configured_colors.background = background;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }
    pub fn set_default_cursor(&self, shape: CursorShape, blinking: bool) {
        self.worker.update(true, move |screen| {
            screen.ghostty.set_default_cursor(shape, blinking);
            ((), true)
        });
    }
    pub fn set_cursor_colors(&self, fg: Option<Rgb>, bg: Option<Rgb>, border: Option<Rgb>) {
        self.worker.update(true, move |screen| {
            screen.cursor_foreground = fg;
            screen.configured_colors.cursor = bg;
            screen.cursor_border = border;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }
    pub fn set_ansi_palette(&self, palette: [Option<Rgb>; 16]) {
        self.worker.update(true, move |screen| {
            screen.configured_colors.ansi = palette;
            screen.apply_ghostty_colors();
            ((), true)
        });
    }
    pub fn modes(&self) -> Modes {
        self.worker
            .try_query(|screen| screen.ghostty.native().modes())
            .unwrap_or_else(|_| self.latest_display().modes)
    }

    /// Modes from the completed display, for pointer feedback while painting.
    pub fn display_modes(&self) -> Modes {
        self.latest_display().modes
    }

    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        let bytes = bytes.to_vec();
        self.screen_input(true, move |_| Ok(bytes))
    }

    fn screen_input(
        &self,
        follow: bool,
        encode: impl FnOnce(&mut Screen) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<()> {
        let writer = self.writer.clone();
        let shared = self.shared.clone();
        self.worker
            .try_update(true, move |screen| match encode(screen) {
                Ok(bytes) => Self::dispatch_input(screen, &shared, &writer, bytes, follow),
                Err(error) => (Err(error), false),
            })?
    }

    fn dispatch_input(
        screen: &mut Screen,
        shared: &Shared,
        writer: &mpsc::Sender<Vec<u8>>,
        bytes: Vec<u8>,
        follow: bool,
    ) -> (Result<()>, bool) {
        if bytes.is_empty() {
            return (Ok(()), false);
        }
        let changed = follow && screen.set_scroll(Scroll::Bottom);
        if follow {
            shared.input_revision.fetch_add(1, Ordering::Release);
        }
        let result = writer
            .send(bytes)
            .map_err(|_| anyhow!("terminal input closed"));
        (result, changed)
    }

    fn encode_input(
        &self,
        encode: impl FnOnce(&mut ghostty::Terminal) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<()> {
        self.screen_input(true, move |screen| encode(&mut screen.ghostty))
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        // Focus replies leave the user's scrollback position in place.
        self.screen_input(false, move |screen| {
            screen.ghostty.native().focus_bytes(focused)
        })
    }
    pub fn key(&self, key: Key, mods: Modifiers) -> Result<()> {
        self.encode_input(move |terminal| terminal.key_bytes(key, mods))
    }

    /// Keyboard flags for this pane's currently active screen.
    pub fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        self.worker
            .query(|screen| screen.ghostty.native().kitty_keyboard_flags())
    }

    /// Send a physical event using the negotiated keyboard protocol. Pair a
    /// release with its press by calling this on the press's terminal session.
    pub fn physical_key(&self, event: PhysicalKeyEvent<'_>) -> Result<KeyDispatch> {
        let PhysicalKeyEvent {
            key,
            action,
            modifiers,
            consumed_modifiers,
            unshifted,
            text,
            composing,
        } = event;
        let text = text.map(str::to_owned);
        let writer = self.writer.clone();
        let shared = self.shared.clone();
        self.worker.try_update(true, move |screen| {
            let event = PhysicalKeyEvent {
                key,
                action,
                modifiers,
                consumed_modifiers,
                unshifted,
                text: text.as_deref(),
                composing,
            };
            match screen.ghostty.physical_key_bytes(event) {
                Ok(Some((bytes, report_release))) => {
                    // A release should leave the viewport in place.
                    let (result, changed) = Self::dispatch_input(
                        screen,
                        &shared,
                        &writer,
                        bytes,
                        action != KeyAction::Release,
                    );
                    (
                        result.map(|()| KeyDispatch::Handled { report_release }),
                        changed,
                    )
                }
                Ok(None) => (Ok(KeyDispatch::Legacy), false),
                Err(error) => (Err(error), false),
            }
        })?
    }

    /// Send committed IME text, which has no physical key identity.
    pub fn ime_commit(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.ime_commit_bytes(&text)))
    }

    /// Batch standalone character messages, retaining one text event per
    /// character when the application requests Kitty associated text.
    pub fn commit_characters(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| {
            let flags = terminal.native().kitty_keyboard_flags();
            if !flags.report_all_keys() || !flags.report_associated_text() {
                return Ok(terminal.text_bytes(&text));
            }
            let mut bytes = Vec::new();
            for character in text.chars() {
                let mut utf8 = [0; 4];
                let text = character.encode_utf8(&mut utf8);
                bytes.extend(input::associated_text_bytes(text));
            }
            Ok(bytes)
        })
    }

    pub fn text(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.text_bytes(&text)))
    }
    pub fn paste(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.paste_bytes(&text)))
    }

    pub fn clipboard_paste_events(&self) -> bool {
        self.worker
            .query(|screen| screen.ghostty.clipboard_paste_events())
    }

    /// Paste formats captured from the system clipboard in response to a user action.
    pub fn paste_clipboard(&self, contents: Vec<ClipboardData>) -> Result<()> {
        self.screen_input(true, move |screen| {
            if screen.ghostty.clipboard_paste_events() {
                screen.collect_native_events();
                let first = screen.pty_replies.len();
                screen.ghostty.announce_clipboard(&contents)?;
                screen.collect_native_events();
                let bytes = screen.pty_replies.split_off(first).concat();
                screen.ghostty.remember_paste(&bytes, contents);
                Ok(bytes)
            } else {
                Ok(contents
                    .iter()
                    .find(|entry| entry.mime == "text/plain")
                    .and_then(|entry| std::str::from_utf8(&entry.bytes).ok())
                    .map_or_else(Vec::new, |text| screen.ghostty.paste_bytes(text)))
            }
        })
    }

    /// Send a pointer event in cell coordinates. If the application requests
    /// pixels, use the center of the cell when its physical size is known.
    pub fn mouse(&self, event: MouseEvent, col: u16, row: u16, mods: Modifiers) -> Result<()> {
        self.encode_input(move |terminal| terminal.mouse_bytes(event, col, row, mods, None))
    }

    /// Send a pointer event with the exact physical position in the pane.
    pub fn mouse_at(
        &self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: MousePixels,
    ) -> Result<()> {
        self.encode_input(move |terminal| terminal.mouse_bytes(event, col, row, mods, Some(pixels)))
    }

    pub fn set_cell_size(&self, width: u32, height: u32) {
        self.worker
            .query(move |screen| screen.ghostty.set_cell_size(width, height));
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let size = Size::new(cols, rows)?;
        let master = worker::lock_or_recover(&self.master);
        let has_pty = master.is_some();
        let change = self.worker.try_query(move |screen| -> Result<_> {
            let (cols, rows) = screen.ghostty.native().grid_size();
            let grid_changed = (cols, rows) != (size.cols, size.rows);
            if grid_changed && !has_pty
                || !grid_changed && !screen.ghostty.native().cell_size_changed()
            {
                // An exited ConPTY may still have output to drain at its previous size.
                return Ok(None);
            }
            let previous = Size { cols, rows };
            screen.collect_native_events();
            let pending = screen.pty_replies.len();
            screen.ghostty.resize(size)?;
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
            let mut replies = screen.take_replies();
            let resize_replies = replies.split_off(pending);
            Ok(Some((previous, grid_changed, replies, resize_replies)))
        })??;
        let Some((previous, grid_changed, mut replies, resize_replies)) = change else {
            return Ok(());
        };
        // ResizePseudoConsole can wait for the output pipe. The parser must
        // stay available to drain it while the platform call runs here.
        diag::PTY_RESIZING.store(true, Ordering::Relaxed);
        let started = std::time::Instant::now();
        let resized = match master.as_ref().filter(|_| grid_changed) {
            Some(pty) => pty.resize(size.pty()),
            None => Ok(()),
        };
        diag::LAST_RESIZE_US.store(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        diag::PTY_RESIZING.store(false, Ordering::Relaxed);
        if resized.is_ok() {
            replies.extend(resize_replies);
        } else {
            let _ = self.worker.try_update(false, move |screen| {
                screen.collect_native_events();
                let pending = screen.pty_replies.len();
                let _ = screen.ghostty.resize(previous);
                screen.normalize_scroll_fraction();
                screen.revision = screen.revision.wrapping_add(1);
                screen.collect_native_events();
                // Neither the failed resize nor its rollback changed the PTY size.
                screen.pty_replies.truncate(pending);
                ((), true)
            });
        }
        drop(master);
        for reply in replies {
            let _ = self.writer.send(reply);
        }
        resized?;
        self.worker.try_update(true, move |screen| {
            if grid_changed {
                screen.multiple_cursors.clip_to(size.cols, size.rows);
            }
            ((), true)
        })?;
        Ok(())
    }
    pub fn scroll(&self, lines: i32) {
        self.set_scroll(Scroll::Delta(lines));
    }
    pub fn scroll_by_prompt(&self, prompts: i16) {
        self.set_scroll(Scroll::Prompts(prompts));
    }
    pub fn scroll_to_bottom(&self) {
        self.set_scroll(Scroll::Bottom);
    }
    pub fn clear_scrollback(&self) {
        self.worker.update(true, |screen| {
            screen.ghostty.clear_scrollback();
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
            ((), true)
        });
    }

    fn set_scroll(&self, action: Scroll) {
        self.worker
            .update(true, move |screen| ((), screen.set_scroll(action)));
    }

    pub fn exited(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }
    pub fn shutdown(&self) {
        #[cfg(windows)]
        if let Some(watch) = &self.interrupt {
            watch.stop();
        }
        if let Some(mut killer) = worker::lock_or_recover(&self.killer).take()
            && !self.exited()
        {
            let _ = killer.kill();
        }
    }
}
impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
impl TerminalSession {
    fn test_write(&self, bytes: &[u8]) {
        let bytes = bytes.to_vec();
        self.worker.update(false, move |screen| {
            screen.write_output(&bytes);
            ((), true)
        });
    }

    fn test_session(
        create: impl FnOnce() -> Screen + Send + 'static,
        notify: impl Fn(TerminalEvent) + Send + Sync + 'static,
        input: crossbeam_channel::Receiver<Vec<u8>>,
        writer: mpsc::Sender<Vec<u8>>,
    ) -> Self {
        let (worker, shared) = worker::start(
            move || Ok(create()),
            Box::new(notify),
            input,
            writer.clone(),
        )
        .unwrap();
        Self {
            #[cfg(windows)]
            interrupt: None,
            shared,
            worker: Arc::new(worker),
            master: Default::default(),
            writer,
            killer: Default::default(),
        }
    }
}

/// Whether portable-pty loaded the ConPTY DLL shipped alongside this exe.
/// Call after opening the PTY.
#[cfg(windows)]
#[doc(hidden)]
#[allow(unsafe_code)]
pub fn bundled_conpty_loaded() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let dll = executable.with_file_name("conpty.dll");
    let path: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The string is terminated. GetModuleHandleW does not load a DLL.
    unsafe { !GetModuleHandleW(path.as_ptr()).is_null() }
}

#[cfg(test)]
mod tests {
    mod multiple_cursors;
    mod osc_effects;
    mod resize;
    mod text_sizing;

    use super::*;
    use crate::control_strings::ControlStrings;
    use std::time::Duration;

    #[test]
    fn published_frame_is_available_while_the_terminal_worker_is_busy() {
        let (notify, output) = mpsc::channel();
        let session = TerminalSession::test_session(
            || {
                let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
                screen.write_output(b"A");
                screen
            },
            move |_| {
                let _ = notify.send(());
            },
            crossbeam_channel::never(),
            mpsc::channel().0,
        );
        let (entered, busy) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        session.worker.schedule_update(move |screen| {
            screen.write_output(b"B");
            entered.send(()).unwrap();
            gate.recv().unwrap();
            true
        });
        busy.recv_timeout(Duration::from_secs(2)).unwrap();

        thread::scope(|scope| {
            let (done, snapshot) = mpsc::channel();
            let session = &session;
            scope.spawn(move || {
                let _ = done.send(session.snapshot());
            });
            let before = snapshot.recv_timeout(Duration::from_secs(2));
            release.send(()).unwrap();
            assert_eq!(
                before
                    .expect("frame read waited for the terminal worker")
                    .cells[1]
                    .text,
                ""
            );
        });
        output.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(session.snapshot().cells[1].text, "B");
    }

    #[test]
    fn clipboard_query_is_answered_released_or_superseded_through_its_request() {
        const TIMEOUT: Duration = Duration::from_secs(2);
        let (events, requests) = mpsc::channel();
        let (write, reads) = crossbeam_channel::bounded(2);
        let (replies, received) = mpsc::channel();
        let session = TerminalSession::test_session(
            || Screen::new(Size::new(8, 2).unwrap()).unwrap(),
            move |event| {
                if let TerminalEvent::ClipboardRead(request) = event {
                    let _ = events.send(request);
                }
            },
            reads,
            replies,
        );
        // The PTY read boundary falls between ESC and backslash.
        write.send(b"\x1b]52;c;?\x1b".to_vec()).unwrap();
        write.send(b"\\".to_vec()).unwrap();
        let request = requests.recv_timeout(TIMEOUT).unwrap();
        request.answer("hi".into());
        assert_eq!(
            received.recv_timeout(TIMEOUT).unwrap(),
            b"\x1b]52;c;aGk=\x1b\\"
        );

        // A denial (drop) and a superseded request release without a reply.
        write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
        drop(requests.recv_timeout(TIMEOUT).unwrap());
        write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
        let older = requests.recv_timeout(TIMEOUT).unwrap();
        write.send(b"\x1b]52;;?\x07".to_vec()).unwrap();
        let newer = requests.recv_timeout(TIMEOUT).unwrap();
        older.answer("stale".into());
        write.send(b"\x1b[5n".to_vec()).unwrap();
        assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[0n");
        newer.answer("ok".into());
        assert_eq!(
            received.recv_timeout(TIMEOUT).unwrap(),
            b"\x1b]52;c;b2s=\x07"
        );

        // A closed pane makes the request inert without keeping its worker alive.
        write.send(b"\x1b]52;c;?\x07".to_vec()).unwrap();
        let orphan = requests.recv_timeout(TIMEOUT).unwrap();
        drop(session);
        orphan.answer("closed".into());
        assert!(received.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn repaint_deadline_and_synchronized_update_timeout_wake_without_more_output() {
        for registered in [false, true] {
            verify_repaint_deadline(registered);
        }
    }

    fn verify_repaint_deadline(registered: bool) {
        let (wake, wakes) = mpsc::channel();

        let (write, reads) = crossbeam_channel::bounded(2);
        let (replies, _received) = mpsc::channel();
        let session = TerminalSession::test_session(
            move || {
                let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
                if registered {
                    let id =
                        inline_anchors::InlineTicket::parse(b"0123456789abcdef0123456789abcdef")
                            .unwrap();
                    assert!(screen.ghostty.register_inline(id));
                }
                screen
            },
            move |_| {
                let _ = wake.send(());
            },
            reads,
            replies,
        );
        session.set_output_refresh_rate(60);
        let next = || {
            wakes
                .recv_timeout(Duration::from_secs(2))
                .expect("frame notification");
            session.shared.pending.store(false, Ordering::Release);
            session
                .snapshot()
                .cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
        };
        write.send(b"A".to_vec()).unwrap();
        assert_eq!(next(), "A");
        // Only B is visible in this read. A pending repaint must not commit C.
        write.send(b"B\x1b[?2026hC".to_vec()).unwrap();
        assert_eq!(next(), "AB");
        assert_eq!(next(), "ABC");
        write.send(b"D\x1b[?2026hE\x1b[?2026l".to_vec()).unwrap();
        assert_eq!(next(), "ABCDE");
    }

    #[test]
    fn vt_grid_styles_history_and_replies() {
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        let (tx, rx) = mpsc::channel();
        controls.advance(&mut screen, b"\x1b]2;test title\x07\x1b[1;3;4;38;2;1;2;3m");
        for slice in "日e\u{301}".as_bytes().chunks(2) {
            controls.advance(&mut screen, slice);
        }
        controls.advance(&mut screen, b"\x1b[7mX\x1b[6n\x1b[0;4;8;9mY");
        screen.handle_events(&tx);
        let frame = screen.frame();
        assert_eq!(frame.title, "test title");
        let first = &frame.cells[0];
        assert_eq!(first.text, "日");
        assert_eq!(first.fg, Rgb { r: 1, g: 2, b: 3 });
        assert!(
            first.bold && first.italic && first.underline.is_some() && first.default_background
        );
        assert!(frame.cells[1].wide_spacer);
        assert_eq!(frame.cells[2].text, "e\u{301}");
        assert_eq!(frame.cells[3].bg, first.fg);
        assert!(!frame.cells[3].default_background);
        let concealed = &frame.cells[4];
        assert!(concealed.text.is_empty());
        assert!(
            concealed.underline.is_none() && !concealed.strikeout && concealed.default_background
        );
        assert_eq!(rx.try_recv().unwrap(), b"\x1b[1;5R");
        controls.advance(&mut screen, b"\x1b[?1049h\x1b[?2004hALT");
        assert!(screen.frame().modes.alternate_screen && screen.frame().modes.bracketed_paste);
        assert!(screen.frame().modes.alternate_scroll);
        controls.advance(&mut screen, b"\x1b[?1007l");
        assert!(!screen.frame().modes.alternate_scroll);
        controls.advance(&mut screen, b"\x1b[?1007h");
        assert!(screen.frame().modes.alternate_scroll);
        controls.advance(&mut screen, b"\x1b[?1049l\r\n1\r\n2\r\n3\r\n4");
        screen.ghostty.scroll(Scroll::Top);
        let frame = screen.frame();
        assert!(frame.scroll_offset > 0);
        assert_eq!(frame.cells[0].text, "日");
    }

    #[test]
    fn ime_overlay_handles_hidden_cursor_wide_graphemes_and_right_margin() {
        let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"abcdefgh\x1b[1;8H\x1b[?25l");
        let mut frame = screen.frame();
        assert!(frame.cursor.is_none());
        let bg = frame.cursor_bg;
        frame.show_preedit("日本e\u{301}", 4, bg);
        assert_eq!(frame.input_position, Some((3, 0)));
        assert_eq!(frame.cells[3].text, "日");
        assert!(frame.cells[4].wide_spacer && frame.cells[5].wide);
        assert_eq!(frame.cells[7].text, "e\u{301}");
        assert_eq!(screen.frame().cells[3].text, "d");
        let mut frame = screen.frame();
        frame.show_preedit("あいうえお", 5, bg);
        assert_eq!(frame.cells[0].text, "い");
        assert_eq!(frame.cells[6].text, "お");
    }

    #[test]
    fn ime_target_clause_uses_utf16_offsets_and_remains_visible() {
        let screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        let mut frame = screen.frame();
        let bg = frame.cursor_bg;
        // A surrogate pair occupies two UTF-16 units; the following combining mark
        // belongs to its base, even when a reported range starts inside that cluster.
        frame.show_preedit_clause("𠮷e\u{301}天", 5, Some(3..5), bg);
        assert_eq!(frame.input_position, Some((2, 0)));
        assert!(frame.cells[..2].iter().all(|c| c.underline.is_none()));
        assert!(frame.cells[2..5].iter().all(|c| c.underline.is_some()));
        let mut frame = screen.frame();
        frame.show_preedit_clause("今日は天気がいいです", 0, Some(3..6), bg);
        assert_eq!(frame.input_position, Some((2, 0)));
        assert_eq!(frame.cells[2].text, "天");
        assert_eq!(frame.cells[6].text, "が");
        let mut frame = screen.frame();
        frame.show_preedit_clause("前あいうえおか", 0, Some(1..7), bg);
        assert_eq!(frame.input_position, Some((0, 0)));
        assert_eq!(frame.cells[0].text, "あ");
        assert_eq!(frame.cells[6].text, "え");
    }

    #[test]
    fn configured_colors_serve_as_defaults_beneath_osc_overrides() {
        let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        let coral = Rgb {
            r: 230,
            g: 80,
            b: 70,
        };
        let background = Rgb {
            r: 20,
            g: 30,
            b: 40,
        };
        let foreground = Rgb {
            r: 180,
            g: 190,
            b: 200,
        };
        screen.configured_colors.background = Some(background);
        screen.configured_colors.foreground = Some(foreground);
        screen.configured_colors.ansi[1] = Some(coral);
        screen.configured_colors.ansi[9] = Some(foreground);
        screen.apply_ghostty_colors();
        controls.advance(&mut screen, b"\x1b[1;31mA\x1b[38;2;1;2;3mB\x1b[0mC");
        let frame = screen.frame();
        assert!(frame.cells[0].bold);
        assert_eq!(frame.cells[0].fg, coral);
        assert_eq!(frame.cells[0].bg, background);
        assert_eq!(frame.cells[1].fg, Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(frame.cells[2].fg, foreground);
        controls.advance(&mut screen, b"\x1b]10;#a0b0c0\x07");
        assert_eq!(
            screen.frame().cells[2].fg,
            Rgb {
                r: 0xa0,
                g: 0xb0,
                b: 0xc0,
            }
        );
        controls.advance(&mut screen, b"\x1b]110\x07");
        assert_eq!(screen.frame().cells[2].fg, foreground);
        controls.advance(&mut screen, b"\x1b]4;1;#abcdef\x07");
        assert_eq!(
            screen.frame().cells[0].fg,
            Rgb {
                r: 0xab,
                g: 0xcd,
                b: 0xef
            }
        );
        controls.advance(&mut screen, b"\x1b]104;1\x07");
        assert_eq!(screen.frame().cells[0].fg, coral);
        assert_eq!(screen.frame().default_bg, background);
        controls.advance(&mut screen, b"\x1b]11;#102030\x07");
        assert_eq!(
            screen.frame().default_bg,
            Rgb {
                r: 16,
                g: 32,
                b: 48
            }
        );
        controls.advance(&mut screen, b"\x1b]111\x07");
        assert_eq!(screen.frame().default_bg, background);
    }

    #[test]
    fn extended_graphemes_use_terminal_columns_across_pty_reads() {
        let cases = [
            ("e\u{301}", 1),
            ("𠮷", 2),
            ("🙂", 2),
            ("👨‍👩‍👧‍👦", 2),
            ("👩🏽‍💻", 2),
            ("👍🏽", 2),
            ("🇯🇵", 2),
            ("☀️", 2),
            ("♥︎", 1),
            ("1️⃣", 2),
            ("ｶ", 1),
            ("カ", 2),
            ("Ａ", 2),
        ];
        for (grapheme, width) in cases {
            let mut screen = Screen::new(Size::new(10, 3).unwrap()).unwrap();
            let mut controls = ControlStrings::default();
            let (tx, rx) = mpsc::channel();
            for byte in grapheme.as_bytes() {
                controls.advance(&mut screen, &[*byte]);
            }
            controls.advance(&mut screen, b"X\x1b[6n");
            screen.handle_events(&tx);
            let frame = screen.frame();
            assert_eq!(frame.cells[0].text, grapheme, "{grapheme:?}");
            assert_eq!(frame.cells[0].wide, width == 2, "{grapheme:?}");
            assert_eq!(frame.cells[1].wide_spacer, width == 2, "{grapheme:?}");
            assert_eq!(frame.cells[width].text, "X", "{grapheme:?}");
            assert_eq!(
                rx.recv().unwrap(),
                format!("\x1b[1;{}R", width + 2).as_bytes()
            );
        }
    }

    #[test]
    fn wide_grapheme_promoted_at_right_edge_wraps_as_one_cell_pair() {
        let mut screen = Screen::new(Size::new(5, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, "abcd☀".as_bytes());
        controls.advance(&mut screen, "️!".as_bytes());
        let frame = screen.frame();
        assert!(frame.cells[4].wide_spacer);
        assert_eq!(frame.cells[5].text, "☀️");
        assert!(frame.cells[6].wide_spacer);
        assert_eq!(frame.cells[7].text, "!");
        assert_eq!(frame.cursor.unwrap().row, 1);
    }

    #[test]
    fn input_respects_negotiated_modes() {
        let mut mode = Screen::new(Size::new(10, 3).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for chunk in b"\x1b[?1004;9001h".chunks(2) {
            controls.advance(&mut mode, chunk);
        }
        assert!(mode.ghostty.native().modes().focus_reporting);
        controls.advance(&mut mode, b"\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;1$y"]);
        controls.advance(&mut mode, b"\x1b[?9001l\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
        controls.advance(&mut mode, b"\x1b[?9001h\x1bc\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
    }
}
