use super::{
    AssetSource, HostCommand, HostEvent,
    protocol::{Asset, Packet, PageEvent},
};
use crate::session_wire::{WireCodec, read_with, write_with};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    io::Write,
    os::windows::io::AsRawHandle,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
    System::Threading::GetCurrentProcess,
};

pub(crate) struct Host {
    commands: SyncSender<HostCommand>,
    events: Receiver<HostEvent>,
}

impl Host {
    pub fn spawn(wake: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        #[cfg(not(test))]
        command.arg("__surface-host");
        #[cfg(test)]
        command
            .args([
                "--ignored",
                "--exact",
                "surface_host::tests::child_process",
                "--nocapture",
            ])
            .env("LAZTTY_TEST_SURFACE_CHILD", "1");
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start WebView2 host")?;
        let mut output = process.stdout.take().context("missing host output")?;
        #[cfg(test)]
        super::tests::skip_test_header(&mut output)?;
        let mut input = process.stdin.take().context("missing host input")?;
        let (commands, incoming) = mpsc::sync_channel(128);
        let (outgoing, events) = mpsc::sync_channel(16);
        thread::Builder::new()
            .name("WebView2 events".into())
            .spawn(move || {
                while let Ok(event) =
                    read_with::<HostEvent<PageEvent>>(&mut output, WireCodec::Binary)
                {
                    if outgoing.send(event.into()).is_err() {
                        return;
                    }
                    wake();
                }
                if outgoing.send(HostEvent::Exited).is_ok() {
                    wake();
                }
            })?;
        thread::Builder::new()
            .name("WebView2 commands".into())
            .spawn(move || {
                for command in incoming {
                    let result = packet(command, &process).and_then(|packet| {
                        write_with(&mut input, &packet, WireCodec::Binary)?;
                        Ok(input.flush()?)
                    });
                    if result.is_err() {
                        break;
                    }
                }
                // Closing the only writer terminates the child's STA loop, including
                // when the entire session server disappears unexpectedly.
                drop(input);
                let _ = process.wait();
            })?;
        Ok(Self { commands, events })
    }

    pub fn send(&self, command: HostCommand) -> Result<()> {
        self.commands
            .try_send(command)
            .map_err(|_| anyhow::anyhow!("WebView2 host unavailable"))
    }

    pub fn try_recv(&self) -> Option<HostEvent> {
        self.events.try_recv().ok()
    }
}

fn packet(command: HostCommand, process: &Child) -> Result<Packet> {
    let asset = if let HostCommand::Mount {
        asset: Some(source),
        ..
    } = &command
    {
        Some(match source.as_ref() {
            AssetSource::Inline(html) => Asset::Inline(STANDARD.encode(html.as_slice())),
            AssetSource::Directory(dir) => {
                let mut target = std::ptr::null_mut();
                // SAFETY: Both process handles and the registered directory are
                // live for this call. The new handle belongs to the child only.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        dir.as_raw_handle(),
                        process.as_raw_handle(),
                        &mut target,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                ensure!(ok != 0, "could not pass asset directory to WebView2 host");
                Asset::Directory(target as usize)
            }
        })
    } else {
        None
    };
    Ok(Packet::new(command, asset))
}
