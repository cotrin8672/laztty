//! For an interactive session launch, keep the calling shell waiting only
//! until the child opens its window or reports a startup error.
use anyhow::{Context, Result, bail};
use std::{
    io::{self, BufRead, BufReader, Write},
    process::{Command, ExitCode, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

static PENDING: AtomicBool = AtomicBool::new(false);

pub(crate) fn child(args: impl Iterator<Item = String>) -> ExitCode {
    PENDING.store(true, Ordering::Relaxed);
    super::run(args)
}

pub(super) fn pending() -> bool {
    PENDING.load(Ordering::Relaxed)
}

pub(crate) fn notify(result: Result<(), String>) -> bool {
    if !PENDING.swap(false, Ordering::Relaxed) {
        return false;
    }
    let _ = writeln!(io::stdout().lock(), "{}", serde_json::json!(result));
    true
}

pub(super) fn start(mut launch: Command) -> Result<()> {
    let mut child = launch
        .arg("__session-window")
        .args(std::env::args_os().skip(2))
        .stdout(Stdio::piped())
        .spawn()
        .context("start session window")?;
    let pipe = child.stdout.take().context("missing window startup pipe")?;
    let mut line = String::new();
    if BufReader::new(pipe).read_line(&mut line)? == 0 {
        bail!("session window exited before opening ({})", child.wait()?);
    }
    let result: Result<(), String> =
        serde_json::from_str(&line).context("invalid window startup result")?;
    result.map_err(anyhow::Error::msg)
}
