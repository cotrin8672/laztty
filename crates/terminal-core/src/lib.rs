//! A shell attached to a native pseudoterminal and a Ghostty VT grid.
mod clipboard;
mod control_strings;
mod copy_mode;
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
mod program_status;
mod user_vars;
pub use user_vars::UserVars;
mod search;
mod selection;
mod webview_placement;
pub use clipboard::{ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat};
pub use copy_mode::{CopyCommand, CopyMotion};
pub use search::{HistorySearch, MatchType};

pub use frame::*;
pub use inline_anchors::InlineAnchor;
pub use input::{
    Key, KeyAction, KeyDispatch, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton,
    MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent,
};
pub use kitty_drop::{KittyDropPosition, KittyDropStatus};
pub use selection::SelectionKind;
pub use webview_placement::{WebviewChange, WebviewPlacement, WebviewState};

use anyhow::{Context, Result, anyhow, ensure};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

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
#[derive(Clone, Copy)]
pub(crate) enum Scroll {
    Delta(i32),
    Prompts(i16),
    #[cfg(test)]
    Top,
    Bottom,
}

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
    clipboard_write: Option<String>,
    program_status: program_status::ProgramStatuses,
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
            clipboard_write: None,
            program_status: Default::default(),
        })
    }

    fn apply_ghostty_colors(&mut self) {
        self.ghostty.set_colors(&self.configured_colors);
    }

    fn observe_render_hold(&mut self) {
        let frame = if self.ghostty.needs_hold_frame() {
            self.collect_native_events();
            self.ghostty.frame_with_overscan(self, true)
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
        use ghostty::NativeEvent;
        match event {
            NativeEvent::Title(title) => {
                self.directory.title(&title);
                self.title = title;
            }
            NativeEvent::ResetTitle => self.title.clear(),
            NativeEvent::Directory(value) => {
                if let Some(report) = directory_report {
                    self.directory.report(report, &value);
                }
            }
            NativeEvent::PtyWrite(bytes) => self.pty_replies.push(bytes),
            NativeEvent::ProgramStatus(report) => self.program_status.report(report),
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
    screen: Mutex<Screen>,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
    pending: AtomicBool,
    output_interval_ns: AtomicU32,
    user_input: AtomicBool,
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
    master: Master,
    writer: mpsc::Sender<Vec<u8>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
}

/// Events emitted from the PTY output thread.
pub enum TerminalEvent {
    Output,
    /// UTF-8 text from OSC 52. Empty text clears the system clipboard.
    ClipboardWrite(String),
}

pub struct TerminalHooks<F> {
    pub notify: F,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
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
        Self::spawn_in(
            argv,
            cols,
            rows,
            color_output,
            &std::env::current_dir()?,
            wake,
        )
    }

    pub fn spawn_in(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        color_output: ColorOutput,
        cwd: &std::path::Path,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_in_with_env(argv, cols, rows, color_output, cwd, &[], wake)
    }

    /// Override or remove inherited variables for this PTY child. `None` removes a variable.
    pub fn spawn_in_with_env(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(&str, Option<&str>)],
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_in_with_geometry(argv, (cols, rows), (0, 0), color_output, cwd, env, wake)
    }

    /// Use known physical cell dimensions for size queries from the first PTY read.
    pub fn spawn_in_with_geometry(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(&str, Option<&str>)],
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_events(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            env,
            move |event| {
                if let TerminalEvent::Output = event {
                    wake();
                }
            },
        )
    }

    /// Start a pane with render notifications and OSC 52 clipboard writes.
    pub fn spawn_with_events(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(&str, Option<&str>)],
        notify: impl Fn(TerminalEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_hooks(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            env,
            TerminalHooks {
                notify,
                clipboard: None,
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
        let mut screen = Screen::new(size)?;
        screen.ghostty.set_cell_size(cell_size.0, cell_size.1);
        if screen.ghostty.cell_size_changed() {
            screen.ghostty.resize(size)?;
        }
        let pair = native_pty_system()
            .openpty(size.pty())
            .context("open pseudoterminal")?;
        if let Some(clipboard) = hooks.clipboard.filter(|backend| backend.supports_kitty()) {
            screen.ghostty.install_clipboard(clipboard)?;
        }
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
        let shared = Arc::new(Shared {
            screen: Mutex::new(screen),
            notify: Box::new(hooks.notify),
            pending: AtomicBool::new(false),
            output_interval_ns: AtomicU32::new(0),
            user_input: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        });
        let (writer, writes) = mpsc::channel::<Vec<u8>>();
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
                if output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        // Bound unread output to two chunks while the user is painting or resizing.
        let (reads, input) = mpsc::sync_channel(2);
        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if reads.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        let parser_shared = shared.clone();
        let replies = writer.clone();
        thread::spawn(move || parse_output(input, parser_shared, replies));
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
            let finished = child_master.lock().unwrap().take();
            drop(finished);
        });
        Ok(Self {
            #[cfg(windows)]
            interrupt,
            shared,
            master,
            writer,
            killer,
        })
    }

    pub fn snapshot(&self) -> Frame {
        self.frame_with_overscan(false)
    }

    pub fn program_status_summary(&self) -> Option<String> {
        self.shared.screen.lock().unwrap().program_status.summary()
    }

    pub fn frame_with_overscan(&self, include_preceding: bool) -> Frame {
        self.acknowledge_redraw();
        self.shared
            .screen
            .lock()
            .unwrap()
            .frame_for_display(include_preceding)
    }

    /// Allow the next notification even when a hidden pane wasn't drawn.
    pub fn acknowledge_redraw(&self) {
        self.shared.pending.store(false, Ordering::Release);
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
        let mut screen = self.shared.screen.lock().unwrap();
        screen.configured_colors.foreground = foreground;
        screen.configured_colors.background = background;
        screen.apply_ghostty_colors();
        drop(screen);
        self.shared.dirty();
    }
    pub fn set_default_cursor(&self, shape: CursorShape, blinking: bool) {
        let mut screen = self.shared.screen.lock().unwrap();
        screen.ghostty.set_default_cursor(shape, blinking);
        drop(screen);
        self.shared.dirty();
    }
    pub fn set_cursor_colors(&self, fg: Option<Rgb>, bg: Option<Rgb>, border: Option<Rgb>) {
        let mut screen = self.shared.screen.lock().unwrap();
        screen.cursor_foreground = fg;
        screen.configured_colors.cursor = bg;
        screen.cursor_border = border;
        screen.apply_ghostty_colors();
        drop(screen);
        self.shared.dirty();
    }
    pub fn set_ansi_palette(&self, palette: [Option<Rgb>; 16]) {
        let mut screen = self.shared.screen.lock().unwrap();
        screen.configured_colors.ansi = palette;
        screen.apply_ghostty_colors();
        drop(screen);
        self.shared.dirty();
    }
    pub fn modes(&self) -> Modes {
        self.shared.screen.lock().unwrap().ghostty.modes()
    }
    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        self.write_input(bytes.to_vec())
    }

    fn write_input(&self, bytes: Vec<u8>) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.scroll_to_bottom();
        self.shared.user_input.store(true, Ordering::Release);
        self.queue_input(bytes)
    }

    fn queue_input(&self, bytes: Vec<u8>) -> Result<()> {
        self.writer
            .send(bytes)
            .map_err(|_| anyhow!("terminal input closed"))
    }

    fn encode_input(
        &self,
        encode: impl FnOnce(&mut ghostty::Terminal) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let bytes = encode(&mut self.shared.screen.lock().unwrap().ghostty)?;
        self.write_input(bytes)
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        let bytes = self
            .shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .focus_bytes(focused)?;
        if bytes.is_empty() {
            return Ok(());
        }
        // Focus replies leave the user's scrollback position in place.
        self.queue_input(bytes)
    }
    pub fn key(&self, key: Key, mods: Modifiers) -> Result<()> {
        self.encode_input(|terminal| terminal.key_bytes(key, mods))
    }

    /// Keyboard flags for this pane's currently active screen.
    pub fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .kitty_keyboard_flags()
    }

    /// Send a physical event using the negotiated keyboard protocol. Pair a
    /// release with its press by calling this on the press's terminal session.
    pub fn physical_key(&self, event: PhysicalKeyEvent<'_>) -> Result<KeyDispatch> {
        let encoded = self
            .shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .physical_key_bytes(event)?;
        let Some((bytes, report_release)) = encoded else {
            return Ok(KeyDispatch::Legacy);
        };
        if event.action == KeyAction::Release {
            // A release after scrolling back should leave the viewport in place.
            if !bytes.is_empty() {
                self.queue_input(bytes)?;
            }
        } else {
            self.write_input(bytes)?;
        }
        Ok(KeyDispatch::Handled { report_release })
    }

    /// Send committed IME text, which has no physical key identity.
    pub fn ime_commit(&self, text: &str) -> Result<()> {
        self.encode_input(|terminal| Ok(terminal.ime_commit_bytes(text)))
    }

    /// Batch standalone character messages, retaining one text event per
    /// character when the application requests Kitty associated text.
    pub fn commit_characters(&self, text: &str) -> Result<()> {
        self.encode_input(|terminal| {
            let flags = terminal.kitty_keyboard_flags();
            if !flags.report_all_keys() || !flags.report_associated_text() {
                return Ok(terminal.text_bytes(text));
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
        self.encode_input(|terminal| Ok(terminal.text_bytes(text)))
    }
    pub fn paste(&self, text: &str) -> Result<()> {
        self.encode_input(|terminal| Ok(terminal.paste_bytes(text)))
    }

    pub fn clipboard_paste_events(&self) -> bool {
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .clipboard_paste_events()
    }

    /// Paste formats captured from the system clipboard in response to a user action.
    pub fn paste_clipboard(&self, contents: Vec<ClipboardData>) -> Result<()> {
        let mut screen = self.shared.screen.lock().unwrap();
        let bytes = if screen.ghostty.clipboard_paste_events() {
            screen.collect_native_events();
            let first = screen.pty_replies.len();
            screen.ghostty.announce_clipboard(&contents)?;
            screen.collect_native_events();
            let bytes = screen.pty_replies.split_off(first).concat();
            screen.ghostty.remember_paste(&bytes, contents);
            bytes
        } else {
            contents
                .iter()
                .find(|entry| entry.mime == "text/plain")
                .and_then(|entry| std::str::from_utf8(&entry.bytes).ok())
                .map_or_else(Vec::new, |text| screen.ghostty.paste_bytes(text))
        };
        drop(screen);
        self.write_input(bytes)
    }
    /// Send a pointer event in cell coordinates. If the application requests
    /// pixels, use the center of the cell when its physical size is known.
    pub fn mouse(&self, event: MouseEvent, col: u16, row: u16, mods: Modifiers) -> Result<()> {
        self.encode_input(|terminal| terminal.mouse_bytes(event, col, row, mods, None))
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
        self.encode_input(|terminal| terminal.mouse_bytes(event, col, row, mods, Some(pixels)))
    }

    pub fn set_cell_size(&self, width: u32, height: u32) {
        self.shared
            .screen
            .lock()
            .unwrap()
            .ghostty
            .set_cell_size(width, height);
    }
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let size = Size::new(cols, rows)?;
        let master = self.master.lock().unwrap();
        let mut screen = self.shared.screen.lock().unwrap();
        let (cols, rows) = screen.ghostty.grid_size();
        let grid_changed = (cols, rows) != (size.cols, size.rows);
        if !grid_changed && !screen.ghostty.cell_size_changed() {
            return Ok(());
        }
        let pty = if grid_changed {
            // The child waiter may have closed the PTY while the parser
            // still has output to drain at the previous grid size.
            let Some(pty) = master.as_ref() else {
                return Ok(());
            };
            Some(pty)
        } else {
            None
        };
        let previous = Size { cols, rows };
        screen.collect_native_events();
        let pending = screen.pty_replies.len();
        screen.ghostty.resize(size)?;
        screen.normalize_scroll_fraction();
        screen.revision = screen.revision.wrapping_add(1);
        let mut replies = screen.take_replies();
        let resize_replies = replies.split_off(pending);
        drop(screen);
        // ResizePseudoConsole can wait for the output pipe. Keep the parser
        // free to drain it, including while the foreground program is flooding it.
        let resized = match pty {
            Some(pty) => pty.resize(size.pty()),
            None => Ok(()),
        };
        if resized.is_ok() {
            replies.extend(resize_replies);
        } else {
            let mut screen = self.shared.screen.lock().unwrap();
            screen.collect_native_events();
            let pending = screen.pty_replies.len();
            let _ = screen.ghostty.resize(previous);
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
            screen.collect_native_events();
            // Neither the failed resize nor its rollback changed the PTY size.
            screen.pty_replies.truncate(pending);
        }
        drop(master);
        for reply in replies {
            let _ = self.writer.send(reply);
        }
        resized?;
        self.shared.dirty();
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
        let mut screen = self.shared.screen.lock().unwrap();
        screen.ghostty.clear_scrollback();
        screen.normalize_scroll_fraction();
        screen.revision = screen.revision.wrapping_add(1);
        drop(screen);
        self.shared.dirty();
    }
    fn set_scroll(&self, action: Scroll) {
        let mut screen = self.shared.screen.lock().unwrap();
        let fraction = std::mem::take(&mut screen.scroll_fraction);
        let old = screen.ghostty.scroll_offset();
        if !matches!(action, Scroll::Bottom) || old != 0 {
            screen.ghostty.scroll(action);
        }
        let changed = fraction != 0.0 || screen.ghostty.scroll_offset() != old;
        drop(screen);
        if changed {
            self.shared.dirty();
        }
    }
    pub fn exited(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }
    pub fn shutdown(&self) {
        #[cfg(windows)]
        if let Some(watch) = &self.interrupt {
            watch.stop();
        }
        if let Some(mut killer) = self.killer.lock().unwrap().take()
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

fn parse_output(
    input: mpsc::Receiver<Vec<u8>>,
    shared: Arc<Shared>,
    replies: mpsc::Sender<Vec<u8>>,
) {
    let mut controls = control_strings::ControlStrings::default();
    let mut next_notify = Instant::now();
    let mut interactive_until = next_notify;
    let mut dirty = false;
    let mut native_hold = None;
    loop {
        let deadline = if dirty {
            Some(native_hold.map_or(next_notify, |deadline: Instant| deadline.min(next_notify)))
        } else {
            native_hold
        };
        let data = match deadline {
            Some(deadline) => {
                match input.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(data) => Some(data),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match input.recv() {
                Ok(data) => Some(data),
                Err(_) => break,
            },
        };

        let mut screen = shared.screen.lock().unwrap();
        if let Some(data) = data {
            dirty |= controls.advance(&mut screen, &data);
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
        }
        native_hold = screen.ghostty.hold_deadline();
        if native_hold.is_some_and(|deadline| deadline <= Instant::now()) {
            dirty |= screen.ghostty.release_render_hold();
            native_hold = None;
        }
        let pending = screen.take_replies();
        let clipboard = screen.clipboard_write.take();
        drop(screen);
        for reply in pending {
            let _ = replies.send(reply);
        }
        if let Some(text) = clipboard {
            (shared.notify)(TerminalEvent::ClipboardWrite(text));
        }

        let now = Instant::now();
        let interval =
            Duration::from_nanos(u64::from(shared.output_interval_ns.load(Ordering::Relaxed)));
        if shared.user_input.swap(false, Ordering::AcqRel) {
            interactive_until = now + interval;
        }
        if dirty && (now >= next_notify || now < interactive_until) {
            shared.dirty();
            dirty = false;
            next_notify = now + interval;
        }
    }
    let mut screen = shared.screen.lock().unwrap();
    screen.ghostty.release_render_hold();
    let pending = screen.take_replies();
    screen.program_status.expire_transient();
    drop(screen);
    for reply in pending {
        let _ = replies.send(reply);
    }
    shared.ended.store(true, Ordering::Release);
    (shared.notify)(TerminalEvent::Output);
}

#[cfg(test)]
mod tests {
    mod resize;

    use super::*;
    use crate::control_strings::ControlStrings;

    #[test]
    fn repaint_deadline_and_synchronized_update_timeout_wake_without_more_output() {
        for registered in [false, true] {
            verify_repaint_deadline(registered);
        }
    }

    fn verify_repaint_deadline(registered: bool) {
        let (wake, wakes) = mpsc::channel();
        let (write, reads) = mpsc::sync_channel(2);
        let (replies, _received) = mpsc::channel();
        let size = Size::new(8, 2).unwrap();
        let mut screen = Screen::new(size).unwrap();
        if registered {
            let id =
                inline_anchors::InlineTicket::parse(b"0123456789abcdef0123456789abcdef").unwrap();
            assert!(screen.ghostty.register(id));
        }
        let shared = Arc::new(Shared {
            screen: Mutex::new(screen),
            notify: Box::new(move |_| {
                let _ = wake.send(());
            }),
            pending: AtomicBool::new(false),
            output_interval_ns: AtomicU32::new(16_666_667),
            user_input: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        });
        let state = shared.clone();
        let parser = thread::spawn(move || parse_output(reads, state, replies));
        let next = || {
            wakes
                .recv_timeout(Duration::from_secs(2))
                .expect("frame notification");
            shared.pending.store(false, Ordering::Release);
            shared
                .screen
                .lock()
                .unwrap()
                .frame()
                .cells
                .into_iter()
                .map(|c| c.text)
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
        drop(write);
        parser.join().unwrap();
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
        screen.configured_colors.background = Some(background);
        screen.configured_colors.ansi[1] = Some(coral);
        screen.apply_ghostty_colors();
        controls.advance(&mut screen, b"\x1b[31mA\x1b[38;2;1;2;3mB");
        let frame = screen.frame();
        assert_eq!(frame.cells[0].fg, coral);
        assert_eq!(frame.cells[0].bg, background);
        assert_eq!(frame.cells[1].fg, Rgb { r: 1, g: 2, b: 3 });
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
        assert!(mode.ghostty.modes().focus_reporting);
        controls.advance(&mut mode, b"\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;1$y"]);
        controls.advance(&mut mode, b"\x1b[?9001l\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
        controls.advance(&mut mode, b"\x1b[?9001h\x1bc\x1b[?9001$p");
        assert_eq!(mode.take_replies(), [b"\x1b[?9001;2$y"]);
    }
}
