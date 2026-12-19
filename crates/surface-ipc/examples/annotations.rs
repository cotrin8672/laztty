//! Run inside a laztty pane with at least 66 columns and 22 rows.
//! The CLI owns the shared drawing for its lifetime. Ctrl+C ends the demo.
#[cfg(windows)]
#[path = "annotations/client.rs"]
mod client;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    client::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This sample requires a Windows laztty pane.");
}
