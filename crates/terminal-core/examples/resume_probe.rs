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
            let image = exe.canonicalize()?;
            ensure!(
                image == Path::new(&expected).canonicalize()?,
                "wrong executable"
            );
            ensure!(args.eq(ARGS.map(OsStr::new)), "argv[1..] mismatch");
            if let Some(cwd) = env::var_os("LAZTTY_PROBE_PTY") {
                ensure!(
                    env::current_dir()?.canonicalize()? == Path::new(&cwd).canonicalize()?,
                    "wrong working directory"
                );
                emit()?;
            }
            if first == NAME {
                return Ok(());
            }
            let path = Path::new(&first);
            ensure!(
                path.is_absolute() && path.canonicalize()? == image,
                "unexpected argv[0]"
            );
            std::process::exit(2);
        }

        let root = exe.parent().context("missing directory")?;
        let a = root.join("A");
        let b = root.join("B");
        let mut rewritten = false;
        for (label, paths, expected) in [
            ("original", vec![root], exe.clone()),
            ("A then B", vec![a.as_path(), b.as_path()], a.join(NAME)),
            ("B then A", vec![b.as_path(), a.as_path()], b.join(NAME)),
        ] {
            println!("PATH: {label}");
            rewritten |= probe(root, &env::join_paths(paths)?, &expected)?;
        }
        if rewritten {
            std::process::exit(2);
        }
        Ok(())
    }

    fn probe(cwd: &Path, path: &OsStr, expected: &Path) -> Result<bool> {
        let pair = native_pty_system().openpty(PtySize {
            cols: 160,
            rows: 40,
            ..Default::default()
        })?;
        let bundled = laztty_core::bundled_conpty_loaded();
        ensure!(
            bundled == env::var_os("LAZTTY_PROBE_SYSTEM").is_none(),
            "wrong ConPTY runtime"
        );
        let mut reader = pair.master.try_clone_reader()?;
        // The inbox console can request the initial cursor position before
        // CreateProcessW returns. The product's terminal answers this request.
        let mut writer = pair.master.take_writer()?;
        let drain = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut output = Vec::new();
            let mut buf = [0; 8192];
            let mut answered = false;
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    return Ok(output);
                }
                output.extend_from_slice(&buf[..n]);
                if !answered && output.windows(4).any(|s| s == b"\x1b[6n") {
                    writer.write_all(b"\x1b[1;1R")?;
                    answered = true;
                }
            }
        });
        let mut command = CommandBuilder::new_with_application(expected, NAME)?;
        command.args(ARGS);
        command.cwd(cwd);
        command.env("PATH", path);
        command.env(IMAGE, expected);
        command.env("LAZTTY_PROBE_PTY", cwd);
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|_| anyhow::anyhow!("probe spawn failed"))?;
        let code = child.wait()?.exit_code();
        drop(pair);
        let output = drain
            .join()
            .map_err(|_| anyhow::anyhow!("PTY reader panicked"))??;
        ensure!(matches!(code, 0 | 2), "probe child failed");
        let matched = frames()
            .filter(|frame| output.windows(frame.len()).any(|s| s == frame.as_bytes()))
            .count();
        println!("ConPTY: image and argv[1..] matched, OSC 7577 {matched}/8");
        // The inbox console may consume unrecognized OSC sequences. Report
        // its transport separately while enforcing argv and image identity.
        if bundled {
            ensure!(matched == 8, "OSC transport mismatch");
        }
        if code == 2 {
            println!("argv[0] changed to the absolute executable path");
        } else {
            println!("argv[0] preserved");
        }
        Ok(code == 2)
    }
}
