use super::{
    AssetSource, HostCommand, HostEvent,
    protocol::{Asset, Packet, PageEvent},
};
use crate::session_wire::{WireCodec, read_with, write_with};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Write,
    os::windows::io::AsRawHandle,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
    System::Threading::GetCurrentProcess,
};

pub(crate) struct Host {
    commands: SyncSender<HostCommand>,
    events: Receiver<HostEvent>,
}

/// Count process start attempts, including failed spawns. Closing even the
/// last document keeps the host alive, so only a missing host uses this budget.
#[derive(Default)]
pub(crate) struct Restart(VecDeque<Instant>);

impl Restart {
    pub fn start(&mut self, command: &HostCommand, now: Instant) -> Result<()> {
        ensure!(
            matches!(
                command,
                HostCommand::Form { .. } | HostCommand::Mount { .. }
            ),
            "missing WebView2 host"
        );
        self.0
            .retain(|at| now.duration_since(*at) < Duration::from_secs(30));
        ensure!(self.0.len() < 3, "WebView2 host restarted too often");
        self.0.push_back(now);
        Ok(())
    }
}

/// A page is visible while any attachment's viewport contains it. Include
/// pages whose first bitmap is still pending, or they would never be painted.
#[derive(Default)]
pub(crate) struct Visibility {
    views: BTreeMap<u64, Vec<u64>>,
    capturing: BTreeSet<u64>,
}

impl Visibility {
    pub fn update(&mut self, view: u64, ids: Vec<u64>) -> bool {
        if ids.is_empty() {
            return self.views.remove(&view).is_some();
        }
        if self.views.get(&view) == Some(&ids) {
            return false;
        }
        self.views.insert(view, ids);
        true
    }

    pub fn sync(&mut self, host: &Host, visible: impl Fn(u64) -> bool) {
        self.views.retain(|&view, _| visible(view));
        let requested: BTreeSet<_> = self.views.values().flatten().copied().collect();
        for &id in self.capturing.symmetric_difference(&requested) {
            if host
                .send(HostCommand::Capture {
                    id,
                    visible: requested.contains(&id),
                })
                .is_err()
            {
                return;
            }
        }
        self.capturing = requested;
    }
}

impl Host {
    #[cfg(test)]
    pub(crate) fn recording() -> (Self, Receiver<HostCommand>) {
        let (commands, receiver) = mpsc::sync_channel(32);
        let (_, events) = mpsc::channel();
        (Self { commands, events }, receiver)
    }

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
