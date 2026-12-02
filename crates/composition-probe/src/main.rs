#[cfg(windows)]
mod probe;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    probe::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("composition-probe requires a Windows desktop session.");
    std::process::ExitCode::FAILURE
}
