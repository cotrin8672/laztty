//! Run via tools/check_resume_launch_windows.py (isolated runtime and timeout).
#[cfg(not(windows))]
fn main() {
    eprintln!("The ConPTY probe requires Windows");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows::run()
}

#[cfg(windows)]
mod windows {
    use anyhow::{Context, Result, ensure};
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::env;
    use std::ffi::OsStr;
    use std::io::{Read, Write, stdout};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    const NAME: &str = "probe.exe";
    const ARGS: [&str; 6] = ["", ";", "$(abc)", "with space\\", "a\"b", "日本語"];
    const IMAGE: &str = "LAZTTY_PROBE_IMAGE";
    // Rex rev 0.6 clear example. The other payloads test transport only.
    const CLEAR: &str = "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
    const PREFIX: &str = "\x1b]7577;";

    fn frames() -> impl Iterator<Item = String> {
        [("BEL", "\x07"), ("ST", "\x1b\\")]
            .into_iter()
            .flat_map(|(label, end)| {
                [0, 2048, 4096, 8192].map(move |size| {
                    let body = if size == 0 {
                        CLEAR.to_owned()
                    } else {
                        "x".repeat(size - PREFIX.len() - end.len())
                    };
                    format!("BEGIN-{label}-{size}{PREFIX}{body}{end}END-{label}-{size}")
                })
            })
    }

    fn emit() -> Result<()> {
        use windows_sys::Win32::System::Console::{
            ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
            SetConsoleMode,
        };
        let mut out = stdout().lock();
        let handle = out.as_raw_handle();
        let mut mode = 0;
        // SAFETY: stdout stays locked, mode is writable and the handle is borrowed only.
        let enabled = unsafe {
            GetConsoleMode(handle, &mut mode) != 0
                && SetConsoleMode(
                    handle,
                    mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
                ) != 0
        };
        ensure!(enabled, "cannot enable VT output");
        for frame in frames() {
            out.write_all(frame.as_bytes())?;
            out.write_all(b"\r\n")?;
            out.flush()?;
        }
        Ok(())
    }

    pub(super) fn run() -> Result<()> {
        let exe = env::current_exe()?;
        if let Some(expected) = env::var_os(IMAGE) {
            let mut args = env::args_os();
            let first = args.next().context("missing argv[0]")?;
            ensure!(exe == Path::new(&expected), "wrong executable");
            ensure!(args.eq(ARGS.map(OsStr::new)), "argv[1..] mismatch");
            if env::var_os("LAZTTY_PROBE_PTY").is_some() {
                emit()?;
            }
            if first == exe {
                std::process::exit(2);
            }
            ensure!(first == NAME, "unexpected argv[0]");
            return Ok(());
        }

        let pair = native_pty_system().openpty(PtySize {
            cols: 160,
            rows: 40,
            ..Default::default()
        })?;
        ensure!(
            laztty_core::bundled_conpty_loaded(),
            "bundled conpty.dll missing"
        );
        let mut reader = pair.master.try_clone_reader()?;
        let mut command = CommandBuilder::new(NAME);
        command.args(ARGS);
        command.env("PATH", exe.parent().context("missing directory")?);
        command.env(IMAGE, &exe);
        command.env("LAZTTY_PROBE_PTY", "1");
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|_| anyhow::anyhow!("probe spawn failed"))?;
        let drain = std::thread::spawn(move || {
            let mut output = Vec::new();
            reader.read_to_end(&mut output).map(|_| output)
        });
        let code = child.wait()?.exit_code();
        drop(pair);
        let output = drain
            .join()
            .map_err(|_| anyhow::anyhow!("PTY reader panicked"))??;
        ensure!(matches!(code, 0 | 2), "probe child failed");
        let matched = frames()
            .filter(|frame| output.windows(frame.len()).any(|s| s == frame.as_bytes()))
            .count();
        println!("Bundled ConPTY: image and argv[1..] matched, OSC 7577 {matched}/8");
        ensure!(matched == 8, "OSC transport mismatch");
        if code == 2 {
            println!("argv[0] changed to the absolute executable path");
            std::process::exit(2);
        }
        println!("argv[0] preserved");
        Ok(())
    }
}
