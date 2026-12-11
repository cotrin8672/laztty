#[cfg(windows)]
mod demo;

#[cfg(windows)]
mod cli {
    use anyhow::{Context, Result, ensure};
    use clap::{Parser, value_parser};
    use laztty_surface::{
        CellSize, Hello, MAX_EVENT, MAX_OPEN_LINE, Open, PIPE_ENV, PIPE_PREFIX, PROTOCOL_VERSION,
        TOKEN_ENV,
    };
    use serde::Serialize;
    use serde_json::Value;
    use std::{
        env,
        fs::{File, OpenOptions},
        io::{self, BufRead, BufReader, Read, Write},
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{PathBuf, absolute},
        ptr, thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::ERROR_PIPE_BUSY,
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::Console::{
            ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
            SetConsoleCtrlHandler, SetConsoleMode, WriteConsoleW,
        },
    };

    #[derive(Parser)]
    #[command(
        name = "laztty-view",
        about = "Open local HTML inline in a laztty pane and print the first JSON value the page sends."
    )]
    struct Args {
        /// Height in terminal rows.
        #[arg(long, value_name = "N", default_value_t = 8, value_parser = value_parser!(u16).range(1..))]
        rows: u16,
        /// Width in terminal columns.
        #[arg(long, value_name = "N", default_value_t = 40, value_parser = value_parser!(u16).range(1..))]
        cols: u16,
        /// Local HTML file, resolved from the caller's working directory.
        #[arg(value_name = "FILE")]
        html: PathBuf,
    }

    impl Args {
        fn request(self) -> Result<Open> {
            Ok(Open {
                v: PROTOCOL_VERSION,
                op: "open".into(),
                html: absolute(&self.html).context("resolve HTML file path")?,
                size: CellSize {
                    rows: self.rows,
                    cols: self.cols,
                },
            })
        }
    }

    fn send(pipe: &mut File, value: &impl Serialize) -> Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        ensure!(bytes.len() <= MAX_OPEN_LINE, "encoded request is too large");
        bytes.push(b'\n');
        pipe.write_all(&bytes).context("write surface request")?;
        Ok(())
    }

    fn receive(pipe: &mut BufReader<File>) -> Result<Value> {
        let mut bytes = Vec::new();
        let limit = MAX_EVENT + 128;
        pipe.take((limit + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .context("read surface reply")?;
        ensure!(
            bytes.len() <= limit && bytes.last() == Some(&b'\n'),
            "truncated or oversized surface reply"
        );
        let reply: Value = serde_json::from_slice(&bytes).context("invalid surface reply")?;
        ensure!(
            reply.get("ok") == Some(&Value::Bool(true)),
            "{}",
            reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("invalid surface reply")
        );
        Ok(reply)
    }

    fn connect(path: &str) -> Result<File> {
        ensure!(
            path.strip_prefix(PIPE_PREFIX)
                .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit())),
            "invalid local surface pipe"
        );
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(path)
            {
                Ok(pipe) => return Ok(pipe),
                Err(error)
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && Instant::now() < until =>
                {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error).context("connect to laztty surface pipe"),
            }
        }
    }

    fn console_mode(console: &File) -> io::Result<u32> {
        let mut mode = 0;
        // SAFETY: `console` is an open file handle and `mode` is a valid out-pointer.
        if unsafe { GetConsoleMode(console.as_raw_handle(), &mut mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(mode)
    }

    fn set_console_mode(console: &File, mode: u32) -> io::Result<()> {
        // SAFETY: `console` is an open console handle.
        if unsafe { SetConsoleMode(console.as_raw_handle(), mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn reserve_rows(console: &File, ticket: &str, rows: u16) -> Result<()> {
        ensure!(
            ticket.len() == 32
                && ticket
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "invalid inline surface ticket"
        );
        // Advance past the current line. ConPTY forwards OSC 633 independently of its text
        // buffer, so the terminal sees the ticket at column zero on the first reserved row.
        let newlines = "\r\n".repeat(usize::from(rows));
        write_console_vt(
            console,
            &format!("\r\n\x1b]633;P;LazttyInline={ticket}\x1b\\{newlines}"),
        )
        .context("reserve inline rows in the pane")
    }

    pub(super) fn open_console() -> Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONOUT$")
            .context("open the pane's console output")
    }

    pub(super) fn write_console_vt(console: &File, text: &str) -> Result<()> {
        let encoded: Vec<u16> = text.encode_utf16().collect();
        let count = u32::try_from(encoded.len()).context("console output too large")?;
        let original = console_mode(console).context("read the pane's console output mode")?;
        let mode = original | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        if mode != original {
            set_console_mode(console, mode).context("enable virtual terminal output")?;
        }
        let mut written = 0;
        // SAFETY: `console` is a valid console handle and `encoded` has `count` UTF-16 code units.
        let ok = unsafe {
            WriteConsoleW(
                console.as_raw_handle(),
                encoded.as_ptr().cast(),
                count,
                &mut written,
                ptr::null(),
            )
        };
        let write = if ok == 0 {
            Err(io::Error::last_os_error())
        } else if written != count {
            Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "console accepted a partial write",
            ))
        } else {
            Ok(())
        };
        let restore = if mode == original {
            Ok(())
        } else {
            set_console_mode(console, original).context("restore the pane's console output mode")
        };
        write.context("write to the pane's console")?;
        restore.context("restore the pane's console output mode")
    }

    pub fn run() -> Result<()> {
        let mut args = env::args_os();
        let name = args.next().unwrap_or_else(|| "laztty-view".into());
        let mut args = args.peekable();
        if args.next_if(|arg| arg == "--test-demo").is_some() {
            return super::demo::run_args(std::iter::once(name).chain(args));
        }
        let request = Args::parse_from(std::iter::once(name).chain(args)).request()?;
        let path = env::var(PIPE_ENV)
            .ok()
            .context("no surface pipe; run inside a laztty pane")?;
        let token = env::var(TOKEN_ENV).ok().context("missing pane token")?;
        // Open the console explicitly so placement also works when stdout is redirected.
        let console = open_console()?;
        console_mode(&console).context("read the pane's console output mode")?;
        // SAFETY: Passing `None` with `FALSE` clears an inherited Ctrl+C ignore flag for this process.
        unsafe {
            SetConsoleCtrlHandler(None, 0);
        }
        let mut pipe = BufReader::new(connect(&path)?);
        send(
            pipe.get_mut(),
            &Hello {
                v: PROTOCOL_VERSION,
                op: "hello".into(),
                token,
            },
        )?;
        receive(&mut pipe)?;
        send(pipe.get_mut(), &request)?;
        let ready = receive(&mut pipe)?;
        let ticket = ready["ticket"]
            .as_str()
            .context("missing inline surface ticket")?;
        reserve_rows(&console, ticket, request.size.rows)?;
        let reply = receive(&mut pipe)?;
        let event = reply
            .get("event")
            .context("surface closed without a page event")?;
        let mut output = std::io::stdout().lock();
        serde_json::to_writer(&mut output, event)?;
        writeln!(output)?;
        Ok(())
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if let Err(error) = cli::run() {
        eprintln!("laztty-view: {error:#}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() {
    eprintln!("laztty-view requires a Windows laztty pane");
    std::process::exit(1);
}
