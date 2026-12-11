//! Exercise the same WebView instance through either placement transport.

#[cfg(windows)]
mod windows {
    use anyhow::{Context, Result, ensure};
    use clap::{Parser, ValueEnum};
    use laztty_surface::{CellRect, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV};
    use serde_json::{Value, json};
    use std::env;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::ptr;
    use std::time::Duration;
    use uds_windows::UnixStream;
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, ReadConsoleW, SetConsoleMode,
    };

    #[derive(Clone, Copy, ValueEnum)]
    enum Transport {
        Socket,
        Apc,
    }

    #[derive(Parser)]
    #[command(about = "Place local HTML from inside a laztty pane")]
    struct Args {
        #[arg(value_enum)]
        transport: Transport,
    }

    fn send(socket: &mut UnixStream, message: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        socket.write_all(&line).context("send a WebView request")
    }

    fn receive(socket: &mut BufReader<UnixStream>) -> Result<Value> {
        let mut line = String::new();
        socket
            .take(4096)
            .read_line(&mut line)
            .context("read a WebView reply")?;
        ensure!(line.ends_with('\n'), "incomplete WebView reply");
        serde_json::from_str(&line).context("decode a WebView reply")
    }

    fn wait_for_compositing(
        socket: &mut BufReader<UnixStream>,
        instance: &str,
        active: bool,
    ) -> Result<()> {
        loop {
            let message = receive(socket)?;
            if message["op"] == "compositing"
                && message["instance"] == instance
                && message["active"] == active
            {
                return Ok(());
            }
        }
    }

    fn write_terminal(text: &str) -> io::Result<()> {
        let mut output = io::stdout().lock();
        output.write_all(text.as_bytes())?;
        output.flush()
    }

    struct ConsoleMode {
        handle: RawHandle,
        original: u32,
    }

    impl ConsoleMode {
        fn change(handle: RawHandle, update: impl FnOnce(u32) -> u32) -> io::Result<Self> {
            let mut original = 0;
            // SAFETY: `handle` is an open console handle and `original` is a valid out-pointer.
            if unsafe { GetConsoleMode(handle, &mut original) } == 0
                // SAFETY: `handle` was validated by `GetConsoleMode` above.
                || unsafe { SetConsoleMode(handle, update(original)) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle, original })
        }
    }

    impl Drop for ConsoleMode {
        fn drop(&mut self) {
            // SAFETY: `self.handle` is the console handle whose original mode was saved on creation.
            unsafe { SetConsoleMode(self.handle, self.original) };
        }
    }

    struct Screen {
        input: ConsoleMode,
        _output: ConsoleMode,
    }

    impl Screen {
        fn enter() -> Result<Self> {
            let input = ConsoleMode::change(io::stdin().as_raw_handle(), |mode| {
                mode & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT)
            })
            .context("enable immediate console input")?;
            let output = ConsoleMode::change(io::stdout().as_raw_handle(), |mode| {
                mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
            })
            .context("enable virtual terminal output")?;
            let screen = Self {
                input,
                _output: output,
            };
            write_terminal("\x1b[?1049h")?;
            Ok(screen)
        }

        fn prompt(&self, text: &str) -> Result<bool> {
            write_terminal(&format!("\x1b[H\x1b[2K{text}"))?;
            loop {
                let mut key = 0_u16;
                let mut read = 0;
                // SAFETY: `self.input.handle` is a valid console input handle and `key` has capacity for 1 UTF-16 unit.
                let ok = unsafe {
                    ReadConsoleW(
                        self.input.handle,
                        ptr::from_mut(&mut key).cast(),
                        1,
                        &mut read,
                        ptr::null(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error()).context("read console input");
                }
                ensure!(read == 1, "console input closed");
                match key {
                    0x0a | 0x0d => return Ok(true), // Enter
                    0x03 => return Ok(false),       // Ctrl+C
                    _ => {}
                }
            }
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            let _ = write_terminal("\x1b[?1049l");
        }
    }

    fn mount(
        transport: Transport,
        socket: &mut UnixStream,
        instance: &str,
        CellRect {
            row,
            col,
            rows,
            cols,
        }: CellRect,
    ) -> Result<()> {
        match transport {
            Transport::Socket => send(
                socket,
                json!({"op":"mount", "instance":instance, "row":row, "col":col,
                       "rows":rows, "cols":cols}),
            ),
            Transport::Apc => {
                // CUP uses 1-based coordinates and APC mounts at the cursor.
                write_terminal(&format!(
                    "\x1b[{};{}H\x1b_Omount;n={instance},r={rows},c={cols}\x1b\\",
                    row + 1,
                    col + 1
                ))?;
                Ok(())
            }
        }
    }

    pub fn run() -> Result<()> {
        let Args { transport } = Args::parse();
        let path = env::var_os(ORZMA_SOCK_ENV).context("run inside a laztty pane")?;
        let token = env::var(ORZMA_TOKEN_ENV).context("missing the laztty pane token")?;
        let root = std::path::absolute("examples")?;
        let stream = UnixStream::connect(path).context("connect to the local WebView socket")?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut socket = BufReader::new(stream);
        send(socket.get_mut(), json!({"op":"hello", "token":token}))?;
        send(
            socket.get_mut(),
            json!({"op":"register", "kind":"dir", "root":root, "entry":"webview-grid.html"}),
        )?;
        let registered = receive(&mut socket).context("register examples/webview-grid.html")?;
        ensure!(
            registered["ok"] == true,
            "register examples/webview-grid.html: {}",
            registered["error"].as_str().unwrap_or("invalid reply")
        );
        let handle = registered["handle"].as_str().context("missing handle")?;
        let instance = registered["instance"]
            .as_str()
            .context("missing instance")?;
        ensure!(
            instance.len() == 32
                && instance
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "invalid placement instance"
        );

        let screen = Screen::enter()?;
        // The user sees the alternate screen before sending either kind of mount.
        if !screen.prompt("Enter to mount the page. Ctrl+C to exit.")? {
            return Ok(());
        }
        mount(
            transport,
            socket.get_mut(),
            instance,
            CellRect {
                row: 2,
                col: 2,
                rows: 8,
                cols: 36,
            },
        )?;
        wait_for_compositing(&mut socket, instance, true).context("wait for the first mount")?;
        if !screen.prompt("Type on the page. Click here and Enter to move it.")? {
            return Ok(());
        }
        mount(
            transport,
            socket.get_mut(),
            instance,
            CellRect {
                row: 3,
                col: 6,
                rows: 9,
                cols: 42,
            },
        )?;
        if !screen.prompt("Enter to unmount the page.")? {
            return Ok(());
        }
        match transport {
            Transport::Socket => send(
                socket.get_mut(),
                json!({"op":"unmount", "instance":instance}),
            )?,
            Transport::Apc => write_terminal(&format!("\x1b_Ounmount;n={instance}\x1b\\"))?,
        }
        wait_for_compositing(&mut socket, instance, false).context("wait for the unmount")?;
        send(
            socket.get_mut(),
            json!({"op":"unregister", "handle":handle}),
        )?;
        screen.prompt("Page unmounted. Enter to return to the shell.")?;
        Ok(())
    }
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Run this example inside a Windows laztty pane.");
    std::process::exit(1);
}
