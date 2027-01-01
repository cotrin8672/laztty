//! A remote window owns one attempt at a time. Never copy an input queue to its successor.
use super::*;
use crate::{session_bridge::Attempt, session_client::remote::Remote};
use std::sync::mpsc;

pub(super) enum State {
    Ready,
    Wait(Instant),
    Connecting(Attempt, mpsc::Receiver<Result<SessionClient>>),
    Snapshot(Instant),
    Paint,
    Stopped,
    Ended,
}
pub(super) struct Link {
    target: Remote,
    pub(super) state: State,
    failures: usize,
    unknown: u8,
    theme: bool,
}

impl Drop for Link {
    fn drop(&mut self) {
        if let State::Connecting(cancel, _) = &self.state {
            cancel.cancel();
        }
    }
}

impl Link {
    pub fn new(target: Remote) -> Self {
        Self {
            target,
            state: State::Snapshot(deadline()),
            failures: 0,
            unknown: 0,
            theme: false,
        }
    }
    fn wake(&self) -> Option<Instant> {
        match self.state {
            State::Wait(at) | State::Snapshot(at) => Some(at),
            _ => None,
        }
    }
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(15)
}

fn retry_delay(n: usize) -> Duration {
    Duration::from_secs([0, 1, 2, 4, 8, 15][n.min(5)])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    Again,
    Stop,
    Unknown,
}

fn classify(error: &anyhow::Error, starting: bool) -> Retry {
    use quinn::ConnectionError;
    if error.is::<crate::session_client::RetryQuic>() {
        return Retry::Again;
    }
    if error.is::<crate::session_client::Rejected>() {
        return Retry::Stop;
    }
    if let Some(reason) = error.downcast_ref::<ConnectionError>() {
        return match reason {
            ConnectionError::ConnectionClosed(close)
                if close.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED =>
            {
                Retry::Again
            }
            ConnectionError::VersionMismatch
            | ConnectionError::TransportError(_)
            | ConnectionError::ConnectionClosed(_) => Retry::Stop,
            _ => Retry::Again,
        };
    }
    // OpenSSH only reports a generic exit status. Consult its diagnostic for
    // startup failures, never to override a typed server or QUIC rejection.
    let text = format!("{error:#}").to_ascii_lowercase();
    let contains = |patterns: &[&str]| patterns.iter().any(|s| text.contains(s));
    if contains(&[
        "permission denied",
        "host key verification failed",
        "host identification has changed",
        "session replaced",
        "incompatible session",
        "invalid certificate",
    ]) {
        Retry::Stop
    } else if (!starting && error.is::<std::io::Error>())
        || contains(&[
            "timed out",
            "timeout",
            "connection reset",
            "could not resolve hostname",
            "network is unreachable",
            "connection refused",
            "quic unavailable",
        ])
    {
        Retry::Again
    } else if starting {
        Retry::Unknown
    } else {
        Retry::Stop
    }
}

impl AttachedWindow {
    pub(super) fn remote_paused(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|link| !matches!(link.state, State::Ready))
    }

    pub(super) fn begin_remote_snapshot(&mut self) {
        let Some(link) = self
            .link
            .as_mut()
            .filter(|link| matches!(link.state, State::Snapshot(_)))
        else {
            return;
        };
        if let Some(old) = self.scene.take() {
            for pane in old.panes {
                self.visual.renderer.forget_pane_images(pane.placement.id);
            }
        }
        self.displayed_layout = None;
        link.state = State::Paint;
    }

    pub(super) fn awaiting_snapshot(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|l| matches!(l.state, State::Snapshot(_)))
    }

    pub(super) fn lost(&mut self, error: anyhow::Error) -> Result<()> {
        let Some(link) = &mut self.link else {
            return Err(error);
        };
        self.client.abort();
        self.visual.surfaces.reset_for_reconnect();
        self.clipboard_reads.cancel();
        self.shell_events.clear();
        self.super_pressed = false;
        self.keys = Keyboard::default();
        self.pointer = pointer::Pointer::default();
        self.file_drag = FileDrag::default();
        self.wheel = wheel::Wheel::default();
        self.shortcut
            .replace(ShortcutState::new(self.options.keys.clone()));
        self.split_transition = None;
        self.presented_split = None;
        self.modal = Default::default();
        self.last_resize = None;
        self.displayed_layout = None;
        if let Ok(handle) = hwnd(&self.window) {
            cancel_ime_composition(handle);
        }
        let text = format!("{error:#}");
        let retry = classify(&error, matches!(link.state, State::Connecting(..)));
        link.unknown = if retry == Retry::Unknown {
            link.unknown + 1
        } else {
            0
        };
        let status = if retry == Retry::Stop || link.unknown >= 3 {
            link.state = State::Stopped;
            "Disconnected (F5 to retry)"
        } else {
            link.state = State::Wait(Instant::now() + retry_delay(link.failures));
            link.failures = link.failures.saturating_add(1);
            "Reconnecting (input paused)"
        };
        self.show_notice(format!("{status} — {text}"));
        self.window.request_redraw();
        Ok(())
    }

    pub(super) fn dispatch_connection(
        &mut self,
        event: &GuiEvent,
    ) -> Result<Option<(bool, Option<Instant>)>> {
        let Some(link) = &mut self.link else {
            return Ok(None);
        };
        if matches!(
            event,
            GuiEvent::Winit(WindowEvent::CloseRequested | WindowEvent::Destroyed)
        ) {
            return Ok(None);
        }
        if matches!(link.state, State::Ready) && !self.client.closed() {
            return Ok(None);
        }
        if matches!(event, GuiEvent::Wake(Wake::ConfigChanged)) {
            self.config.arm();
        }
        if matches!(event, GuiEvent::Message(WM_SETTINGCHANGE, _, _)) {
            link.theme = true;
        }
        if let GuiEvent::Winit(WindowEvent::Focused(focus)) = event {
            let changed = self.focused != *focus;
            self.focused = *focus;
            if matches!(link.state, State::Snapshot(_) | State::Paint) {
                self.client.focus(*focus);
                // The first snapshot sends the initial terminal focus itself.
                if changed && matches!(link.state, State::Paint) {
                    self.input(Input::Focus(*focus));
                }
            }
        }
        match event {
            GuiEvent::Winit(WindowEvent::RedrawRequested) => self.paint()?,
            GuiEvent::Winit(
                WindowEvent::Resized(_)
                | WindowEvent::Occluded(false)
                | WindowEvent::ScaleFactorChanged { .. },
            ) => self.resize()?,
            _ => {}
        }
        self.advance_connection(event)?;
        let link = self.link.as_ref().unwrap();
        if matches!(link.state, State::Ended) {
            return Ok(Some((true, None)));
        }
        if matches!(link.state, State::Ready) {
            return Ok(Some((false, self.check_timers(Instant::now()))));
        }
        Ok(Some((
            false,
            link.wake().into_iter().chain(self.software_retry).min(),
        )))
    }

    fn advance_connection(&mut self, event: &GuiEvent) -> Result<()> {
        let pane = self.active_pane();
        let link = self.link.as_mut().unwrap();
        match &mut link.state {
            State::Wait(at) if Instant::now() >= *at => {
                link.target.attempt += 1;
                let target = link.target.clone();
                let mut filter = self.options.shell_handlers.filter();
                filter.desktop_notifications = true;
                let (tx, rx) = mpsc::sync_channel(1);
                let cancel = Attempt::default();
                let stop = cancel.clone();
                let proxy = self.output_proxy.clone();
                std::thread::Builder::new()
                    .name("session reconnect".into())
                    .spawn(move || {
                        let result = target.connect(filter, pane, false, stop);
                        if tx.send(result).is_ok() {
                            let _ = proxy.send_event(Wake::Output);
                        }
                    })?;
                link.state = State::Connecting(cancel, rx);
            }
            State::Connecting(_, rx) => {
                let client = match rx.try_recv() {
                    Ok(Ok(c)) => c,
                    Ok(Err(e)) => return self.lost(e),
                    Err(mpsc::TryRecvError::Empty) => return Ok(()),
                    Err(e) => return self.lost(e.into()),
                };
                (self.client, self.queued) =
                    match Self::start_connection(client, &self.output_proxy, None) {
                        Ok(pair) => pair,
                        Err(e) => return self.lost(e),
                    };
                link.state = State::Snapshot(deadline());
                self.focused = self.window.has_focus();
                self.client.focus(self.focused);
                self.resize()?;
            }
            State::Ready | State::Snapshot(_) | State::Paint => {
                if matches!(link.state, State::Snapshot(at) if Instant::now() >= at) {
                    return self.lost(anyhow::anyhow!("initial screen timeout"));
                }
                if self.client.closed() || matches!(event, GuiEvent::Wake(Wake::Output)) {
                    self.queued.store(false, Ordering::Release);
                    match self.update_from_server() {
                        Ok(true) => {
                            self.link.as_mut().unwrap().state = State::Ended;
                            return Ok(());
                        }
                        Ok(false) => {}
                        Err(e) => return self.lost(e),
                    }
                }
                let displayed = self.layout_displayed();
                let link = self.link.as_mut().unwrap();
                if crate::remote_display::ready(matches!(link.state, State::Paint), displayed) {
                    link.state = State::Ready;
                    self.frame_interval = crate::gui::monitor_interval(&self.window);
                    link.failures = 0;
                    link.unknown = 0;
                    self.notice = None;
                    self.title = WindowTitle::default();
                    if std::mem::take(&mut link.theme) {
                        self.set_appearance(crate::options::system_appearance())?;
                    }
                    self.resize()?;
                    self.receive_surfaces();
                    self.poll_surfaces()?;
                    self.decide_clipboard_reads()?;
                    self.poll_shell_events();
                    self.refresh_title();
                }
            }
            State::Stopped
                if matches!(
                    event,
                    GuiEvent::Winit(WindowEvent::KeyboardInput { event, .. })
                        if event.physical_key == winit::keyboard::KeyCode::F5 && event.state.is_pressed()
                ) =>
            {
                link.unknown = 0;
                link.state = State::Wait(Instant::now());
            }
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn transport_retries_distinguish_capacity_from_authentication_and_protocol_failures() {
    use quinn::{ConnectionClose, ConnectionError, TransportErrorCode};
    let closed = |error_code| {
        ConnectionError::ConnectionClosed(ConnectionClose {
            error_code,
            frame_type: None,
            reason: Default::default(),
        })
        .into()
    };
    let eof = || anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
    assert_eq!(
        classify(&crate::session_client::RetryQuic.into(), true),
        Retry::Again
    );
    assert_eq!(classify(&eof(), false), Retry::Again);
    assert_eq!(classify(&eof(), true), Retry::Unknown);
    assert_eq!(
        classify(&eof().context("Permission denied"), true),
        Retry::Stop
    );
    assert_eq!(
        classify(&closed(TransportErrorCode::CONNECTION_REFUSED), true),
        Retry::Again
    );
    assert_eq!(
        classify(&closed(TransportErrorCode::PROTOCOL_VIOLATION), true),
        Retry::Stop
    );
    assert_eq!(
        classify(&ConnectionError::TimedOut.into(), false),
        Retry::Again
    );
}
