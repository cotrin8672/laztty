//! A shell attached to a native pseudoterminal and an Alacritty VT grid.
mod control_strings;
mod copy_mode;
mod directory;
mod frame;
mod graphemes;
mod input;
#[cfg(windows)]
mod interrupt;
mod links;
mod search;
mod selection;
pub use copy_mode::{CopyCommand, CopyMotion};
pub use search::{HistorySearch, MatchType};

pub use frame::*;
pub use input::{Key, Modifiers, MouseButton, MouseEvent};
pub use selection::SelectionKind;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::{Config, Osc52};
use alacritty_terminal::vte::ansi::Processor;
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
impl Dimensions for Size {
    fn columns(&self) -> usize {
        self.cols.into()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn total_lines(&self) -> usize {
        self.rows.into()
    }
}

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Event>>>);
impl EventListener for Events {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}

struct Screen {
    revision: u64,
    last_search: (String, MatchType),
    copy_state: copy_mode::CopyState,
    cursor_foreground: Option<Rgb>,
    cursor_border: Option<Rgb>,
    configured_colors: alacritty_terminal::term::color::Colors,
    win32_input: bool,
    join_previous: bool,
    cluster: String,
    term: Term<Events>,
    events: Events,
    title: String,
    directory: directory::Directory,
}
impl Screen {
    fn new(size: Size) -> Self {
        let events = Events::default();
        let config = Self::config(CursorShape::Block, true);
        Self {
            revision: 0,
            last_search: Default::default(),
            copy_state: Default::default(),
            cursor_foreground: None,
            cursor_border: None,
            term: Term::new(config, &size, events.clone()),
            configured_colors: Default::default(),
            win32_input: false,
            join_previous: false,
            cluster: String::new(),
            events,
            title: String::new(),
            directory: Default::default(),
        }
    }
    fn config(shape: CursorShape, blinking: bool) -> Config {
        use alacritty_terminal::vte::ansi as vt;
        let shape = match shape {
            CursorShape::Block => vt::CursorShape::Block,
            CursorShape::Beam => vt::CursorShape::Beam,
            CursorShape::Underline => vt::CursorShape::Underline,
        };
        Config {
            osc52: Osc52::Disabled,
            default_cursor_style: vt::CursorStyle { shape, blinking },
            ..Default::default()
        }
    }
    fn handle_events(&mut self, writer: &mpsc::Sender<Vec<u8>>) {
        for event in self.events.0.lock().unwrap().drain(..) {
            let reply = match event {
                Event::Title(title) => {
                    self.directory.title(&title);
                    self.title = title;
                    continue;
                }
                Event::ResetTitle => {
                    self.title.clear();
                    continue;
                }
                Event::PtyWrite(text) => text,
                Event::ColorRequest(i, make) => make(frame::palette(
                    self.term.colors(),
                    &self.configured_colors,
                    i,
                )),
                Event::TextAreaSizeRequest(make) => make(WindowSize {
                    num_cols: self.term.columns() as u16,
                    num_lines: self.term.screen_lines() as u16,
                    cell_width: 0,
                    cell_height: 0,
                }),
                _ => continue,
            };
            let _ = writer.send(reply.into_bytes());
        }
    }
}

struct Shared {
    screen: Mutex<Screen>,
    wake: Box<dyn Fn() + Send + Sync>,
    pending: AtomicBool,
    output_interval_ns: AtomicU32,
    user_input: AtomicBool,
    ended: AtomicBool,
}
impl Shared {
    fn dirty(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            (self.wake)();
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorOutput {
    #[default]
    Auto,
    Always,
    Never,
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
        let (program, args) = argv.split_first().context("missing shell executable")?;
        let size = Size::new(cols, rows)?;
        let pair = native_pty_system()
            .openpty(size.pty())
            .context("open pseudoterminal")?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut output = pair.master.take_writer()?;
        let mut command = CommandBuilder::new(program);
        command.args(args);
        // portable-pty rebuilds the Windows PATH from the registry. Preserve
        // launch-specific paths (build outputs, toolchains, virtual environments).
        #[cfg(windows)]
        match std::env::var_os("PATH") {
            Some(path) => command.env("Path", path),
            None => command.env_remove("Path"),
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
        for &(name, value) in env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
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
            screen: Mutex::new(Screen::new(size)),
            wake: Box::new(wake),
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
        self.acknowledge_redraw();
        self.shared.screen.lock().unwrap().frame()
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
        screen.configured_colors[256] = foreground;
        screen.configured_colors[257] = background;
        drop(screen);
        self.shared.dirty();
    }
    pub fn set_default_cursor(&self, shape: CursorShape, blinking: bool) {
        self.shared
            .screen
            .lock()
            .unwrap()
            .term
            .set_options(Screen::config(shape, blinking));
        self.shared.dirty();
    }
    pub fn set_cursor_colors(&self, fg: Option<Rgb>, bg: Option<Rgb>, border: Option<Rgb>) {
        let mut screen = self.shared.screen.lock().unwrap();
        screen.cursor_foreground = fg;
        screen.configured_colors[258] = bg;
        screen.cursor_border = border;
        drop(screen);
        self.shared.dirty();
    }
    pub fn set_ansi_palette(&self, palette: [Option<Rgb>; 16]) {
        let mut screen = self.shared.screen.lock().unwrap();
        for (index, color) in palette.into_iter().enumerate() {
            screen.configured_colors[index] = color;
        }
        drop(screen);
        self.shared.dirty();
    }
    pub fn modes(&self) -> Modes {
        (*self.shared.screen.lock().unwrap().term.mode()).into()
    }
    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.scroll_to_bottom();
        self.shared.user_input.store(true, Ordering::Release);
        self.writer
            .send(bytes.to_vec())
            .map_err(|_| anyhow!("terminal input closed"))
    }
    pub fn focus(&self, focused: bool) -> Result<()> {
        if self.modes().focus_reporting {
            // Focus notifications are terminal replies. They must not move a
            // user's scrollback viewport or dismiss an in-progress selection.
            self.writer
                .send(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec())
                .map_err(|_| anyhow!("terminal input closed"))?;
        }
        Ok(())
    }
    pub fn key(&self, key: Key, mods: Modifiers) -> Result<()> {
        let screen = self.shared.screen.lock().unwrap();
        let mode = *screen.term.mode();
        let win32 = screen.win32_input;
        drop(screen);
        // ConPTY drops NUL in VT input mode, including the NUL generated
        // from a native Ctrl+Space record. Send the disambiguated chord to
        // full-screen VT clients, retaining console records for line editors.
        if matches!(key, Key::Space)
            && mods.ctrl
            && (mode.contains(alacritty_terminal::term::TermMode::DISAMBIGUATE_ESC_CODES)
                || (win32 && Modes::from(mode).alternate_screen))
        {
            self.write(&input::modified_space(mods))
        } else if win32 {
            self.write(&input::win32_key(key, mods))
        } else {
            self.write(&input::key_bytes(key, mods, Modes::from(mode).app_cursor))
        }
    }
    pub fn text(&self, text: &str) -> Result<()> {
        if text.is_ascii() {
            return self.write(text.as_bytes());
        }
        let win32 = self.shared.screen.lock().unwrap().win32_input;
        self.write(&input::text_bytes(text, win32))
    }
    pub fn paste(&self, text: &str) -> Result<()> {
        let screen = self.shared.screen.lock().unwrap();
        let bracketed = Modes::from(*screen.term.mode()).bracketed_paste;
        let win32 = screen.win32_input;
        drop(screen);
        self.write(&input::paste_bytes(text, bracketed, win32))
    }
    pub fn mouse(&self, event: MouseEvent, col: u16, row: u16, mods: Modifiers) -> Result<()> {
        let mode = *self.shared.screen.lock().unwrap().term.mode();
        self.write(&input::mouse_bytes(event, col, row, mods, mode))
    }
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let size = Size::new(cols, rows)?;
        let master = self.master.lock().unwrap();
        let mut screen = self.shared.screen.lock().unwrap();
        if screen.term.columns() == size.columns()
            && screen.term.screen_lines() == size.screen_lines()
        {
            return Ok(());
        }
        let pty = master.as_ref().context("terminal closed")?;
        let previous = Size {
            cols: screen.term.columns() as u16,
            rows: screen.term.screen_lines() as u16,
        };
        screen.join_previous = false;
        screen.term.resize(size);
        screen.revision = screen.revision.wrapping_add(1);
        drop(screen);
        // ResizePseudoConsole can wait for the output pipe. Keep the parser
        // free to drain it, including while the foreground program is flooding it.
        if let Err(error) = pty.resize(size.pty()) {
            let mut screen = self.shared.screen.lock().unwrap();
            screen.term.resize(previous);
            screen.revision = screen.revision.wrapping_add(1);
            return Err(error);
        }
        drop(master);
        self.shared.dirty();
        Ok(())
    }
    pub fn scroll(&self, lines: i32) {
        self.set_scroll(Scroll::Delta(lines));
    }
    pub fn scroll_to_bottom(&self) {
        self.set_scroll(Scroll::Bottom);
    }
    pub fn clear_scrollback(&self) {
        use alacritty_terminal::vte::ansi::{ClearMode, Handler};
        let mut screen = self.shared.screen.lock().unwrap();
        screen.term.clear_screen(ClearMode::Saved);
        screen.revision = screen.revision.wrapping_add(1);
        drop(screen);
        self.shared.dirty();
    }
    fn set_scroll(&self, action: Scroll) {
        let mut screen = self.shared.screen.lock().unwrap();
        let old = screen.term.grid().display_offset();
        if matches!(action, Scroll::Bottom) && old == 0 {
            return;
        }
        screen.term.scroll_display(action);
        let changed = screen.term.grid().display_offset() != old;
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
    let mut parser: Processor = Processor::new();
    let mut controls = control_strings::ControlStrings::default();
    // Publish the first change immediately. During continuous output, leave
    // a short window for additional PTY reads to share the same repaint.
    let mut next_notify = Instant::now();
    let mut interactive_until = next_notify;
    let mut dirty = false;
    loop {
        let sync = parser.sync_timeout().sync_timeout();
        let deadline = if dirty {
            Some(sync.map_or(next_notify, |t| t.min(next_notify)))
        } else {
            sync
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
            controls.advance(&mut parser, &mut screen, &data);
            dirty |= parser.sync_bytes_count() < data.len();
        }
        if parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|t| t <= Instant::now())
        {
            parser.stop_sync(&mut *screen);
            dirty = true;
        }
        screen.revision = screen.revision.wrapping_add(1);
        screen.handle_events(&replies);
        drop(screen);
        let now = Instant::now();
        let interval =
            Duration::from_nanos(u64::from(shared.output_interval_ns.load(Ordering::Relaxed)));
        if shared.user_input.swap(false, Ordering::AcqRel) {
            // A single response may arrive in multiple ConPTY reads. Publish
            // all of them promptly during the first refresh after user input.
            interactive_until = now + interval;
        }
        if dirty && (now >= next_notify || now < interactive_until) {
            shared.dirty();
            dirty = false;
            next_notify = now + interval;
        }
    }
    let mut screen = shared.screen.lock().unwrap();
    parser.stop_sync(&mut *screen);
    screen.handle_events(&replies);
    drop(screen);
    shared.ended.store(true, Ordering::Release);
    (shared.wake)();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repaint_deadline_and_synchronized_update_timeout_wake_without_more_output() {
        let (wake, wakes) = mpsc::channel();
        let (write, reads) = mpsc::sync_channel(2);
        let (replies, _received) = mpsc::channel();
        let shared = Arc::new(Shared {
            screen: Mutex::new(Screen::new(Size::new(8, 2).unwrap())),
            wake: Box::new(move || {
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
        let mut screen = Screen::new(Size::new(10, 3).unwrap());
        let mut parser: Processor = Processor::new();
        let (tx, rx) = mpsc::channel();
        parser.advance(&mut screen, b"\x1b]2;test title\x07\x1b[1;3;4;38;2;1;2;3m");
        for slice in "日e\u{301}".as_bytes().chunks(2) {
            parser.advance(&mut screen, slice);
        }
        parser.advance(&mut screen, b"\x1b[7mX\x1b[6n\x1b[0;4;8;9mY");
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
        parser.advance(&mut screen, b"\x1b[?1049h\x1b[?2004hALT");
        assert!(screen.frame().modes.alternate_screen && screen.frame().modes.bracketed_paste);
        assert!(screen.frame().modes.alternate_scroll);
        parser.advance(&mut screen, b"\x1b[?1007l");
        assert!(!screen.frame().modes.alternate_scroll);
        parser.advance(&mut screen, b"\x1b[?1007h");
        assert!(screen.frame().modes.alternate_scroll);
        parser.advance(&mut screen, b"\x1b[?1049l\r\n1\r\n2\r\n3\r\n4");
        screen.term.scroll_display(Scroll::Top);
        let frame = screen.frame();
        assert!(frame.scroll_offset > 0);
        assert_eq!(frame.cells[0].text, "日");
    }

    #[test]
    fn ime_overlay_handles_hidden_cursor_wide_graphemes_and_right_margin() {
        let mut screen = Screen::new(Size::new(8, 2).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(&mut screen, b"abcdefgh\x1b[1;8H\x1b[?25l");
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
        let screen = Screen::new(Size::new(8, 2).unwrap());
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
        let mut screen = Screen::new(Size::new(10, 3).unwrap());
        let mut parser: Processor = Processor::new();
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
        screen.configured_colors[257] = Some(background);
        screen.configured_colors[1] = Some(coral);
        parser.advance(&mut screen, b"\x1b[31mA\x1b[38;2;1;2;3mB");
        let frame = screen.frame();
        assert_eq!(frame.cells[0].fg, coral);
        assert_eq!(frame.cells[0].bg, background);
        assert_eq!(frame.cells[1].fg, Rgb { r: 1, g: 2, b: 3 });
        parser.advance(&mut screen, b"\x1b]4;1;#abcdef\x07");
        assert_eq!(
            screen.frame().cells[0].fg,
            Rgb {
                r: 0xab,
                g: 0xcd,
                b: 0xef
            }
        );
        parser.advance(&mut screen, b"\x1b]104;1\x07");
        assert_eq!(screen.frame().cells[0].fg, coral);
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
            let mut screen = Screen::new(Size::new(10, 3).unwrap());
            let mut parser: Processor = Processor::new();
            let (tx, rx) = mpsc::channel();
            for byte in grapheme.as_bytes() {
                parser.advance(&mut screen, &[*byte]);
            }
            parser.advance(&mut screen, b"X\x1b[6n");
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
        let mut screen = Screen::new(Size::new(5, 3).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(&mut screen, "abcd☀".as_bytes());
        parser.advance(&mut screen, "️!".as_bytes());
        let frame = screen.frame();
        assert!(frame.cells[4].wide_spacer);
        assert_eq!(frame.cells[5].text, "☀️");
        assert!(frame.cells[6].wide_spacer);
        assert_eq!(frame.cells[7].text, "!");
        assert_eq!(frame.cursor.unwrap().row, 1);
    }

    #[test]
    fn input_respects_negotiated_modes() {
        let mut mode = Screen::new(Size::new(10, 3).unwrap());
        let mut parser: Processor = Processor::new();
        for chunk in b"\x1b[?1004;9001h".chunks(2) {
            parser.advance(&mut mode, chunk);
        }
        assert!(mode.win32_input);
        parser.advance(&mut mode, b"\x1b[?9001l");
        assert!(!mode.win32_input);
        parser.advance(&mut mode, b"\x1b[?9001h\x1bc");
        assert!(!mode.win32_input);
        use alacritty_terminal::term::TermMode;
        let plain = Modifiers::default();
        assert_eq!(input::key_bytes(Key::Up, plain, true), b"\x1bOA");
        assert_eq!(
            input::key_bytes(
                Key::Left,
                Modifiers {
                    ctrl: true,
                    ..plain
                },
                false
            ),
            b"\x1b[1;5D"
        );
        assert_eq!(input::paste_bytes("a\r\nb", false, false), b"a\rb");
        assert_eq!(
            input::paste_bytes("a\x1b[201~b", true, false),
            b"\x1b[200~a[201~b\x1b[201~"
        );
        let report = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
        assert_eq!(
            input::mouse_bytes(MouseEvent::Release(MouseButton::Left), 4, 2, plain, report),
            b"\x1b[<0;5;3m"
        );
        assert!(input::mouse_bytes(MouseEvent::Move(None), 4, 2, plain, report).is_empty());
    }
}
