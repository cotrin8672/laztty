use super::{Host, Wake, multiplexer::PaneId, webview::PaneWebView};
use crate::webview::{Page, WebView};
use anyhow::Result;
use laztty_core::InlineAnchor;
use laztty_surface::{CellSize, Responder, ServerEvent, SurfaceServer};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
use winit::event_loop::EventLoopProxy;

const ANCHOR_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct PaneForms {
    receiver: mpsc::Receiver<ServerEvent>,
    server: SurfaceServer,
}

impl PaneForms {
    pub(super) fn start(proxy: EventLoopProxy<Wake>) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let server = SurfaceServer::start(move |event| {
            if sender.send(event).is_ok() {
                let _ = proxy.send_event(Wake::FormRequest);
            }
        })?;
        Ok(Self { receiver, server })
    }

    pub(super) fn child_env(&self) -> [(String, String); 2] {
        self.server.child_env()
    }
}

pub(super) struct CliForm {
    pub(super) pane: PaneWebView,
    pub(super) size: CellSize,
    connection: u64,
    ticket: String,
    pending: Option<(Page, Instant)>,
    reply: Responder,
}

impl CliForm {
    fn close(self, result: std::result::Result<Value, String>) {
        drop(self.pane);
        self.reply.complete(result);
    }
}

impl Host {
    pub(super) fn poll_form_requests(&mut self) {
        while let Some((pane, event)) = self.form_listeners.iter().find_map(|(&pane, listener)| {
            listener.receiver.try_recv().ok().map(|event| (pane, event))
        }) {
            match event {
                ServerEvent::Open {
                    owner,
                    html,
                    size,
                    ticket,
                    ready,
                    reply,
                } => {
                    ready.complete(self.register_cli_form(pane, owner, html, size, ticket, reply));
                }
                ServerEvent::Disconnected { owner } => {
                    if self
                        .cli_form
                        .as_ref()
                        .is_some_and(|form| form.pane.owner == pane && form.connection == owner)
                    {
                        self.finish_form(Err("The form caller disconnected".into()));
                    }
                }
            }
        }
    }

    fn register_cli_form(
        &mut self,
        pane: PaneId,
        connection: u64,
        html: PathBuf,
        size: CellSize,
        ticket: String,
        reply: Responder,
    ) -> std::result::Result<(), String> {
        let session = self
            .session
            .session(pane)
            .ok_or("The calling terminal pane closed")?;
        if self.cli_form.is_some() {
            return Err("A WebView2 form is already open in this window".into());
        }
        let page = Page::new(&html).map_err(|error| {
            eprintln!("laztty: open WebView2 form: {error:#}");
            "Could not open the WebView2 form".to_owned()
        })?;
        if !session.register_inline_anchor(&ticket) {
            return Err("Could not register the form's terminal output line".into());
        }
        session.acknowledge_redraw();
        self.cli_form = Some(CliForm {
            pane: PaneWebView::new(pane),
            size,
            connection,
            ticket,
            pending: Some((page, Instant::now() + ANCHOR_TIMEOUT)),
            reply,
        });
        Ok(())
    }

    pub(super) fn form_anchor(&self) -> Option<InlineAnchor> {
        let form = self.cli_form.as_ref()?;
        let session = self.session.session(form.pane.owner)?;
        Some(session.inline_anchor(&form.ticket))
    }

    pub(super) fn form_anchor_deadline(&self) -> Option<Instant> {
        self.cli_form
            .as_ref()?
            .pending
            .as_ref()
            .map(|(_, deadline)| *deadline)
    }

    pub(super) fn advance_form_anchor(&mut self, now: Instant) {
        let Some(form) = &self.cli_form else {
            return;
        };
        if self.window.is_minimized() == Some(true)
            && let Some(session) = self.session.session(form.pane.owner)
        {
            // The hidden renderer does not take a snapshot to rearm output wakes.
            session.acknowledge_redraw();
        }
        match self.form_anchor() {
            Some(InlineAnchor::Positioned { .. } | InlineAnchor::Hidden) => self.mount_cli_form(),
            Some(InlineAnchor::Retired) => {
                self.finish_form(Err("The form's terminal output line is unavailable".into()))
            }
            Some(InlineAnchor::Pending)
                if self
                    .form_anchor_deadline()
                    .is_some_and(|deadline| deadline <= now) =>
            {
                self.finish_form(Err(
                    "Timed out waiting for the form's terminal output marker".into(),
                ));
            }
            None => self.finish_form(Err("The calling terminal pane closed".into())),
            Some(InlineAnchor::Pending) => (),
        }
    }

    fn mount_cli_form(&mut self) {
        let Some((page, _)) = self.cli_form.as_mut().and_then(|form| form.pending.take()) else {
            return;
        };
        let view = (|| -> Result<WebView> {
            let overlay = self.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            WebView::start_form(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })
        })();
        match view {
            Ok(view) => {
                self.pause_configured_webview();
                self.cli_form.as_mut().unwrap().pane.view = Some(view);
                self.place_webview((self.size.0, self.size.1));
            }
            Err(error) => self.form_failed(error),
        }
    }

    pub(super) fn poll_cli_form(&mut self) {
        let Some(view) = self
            .cli_form
            .as_mut()
            .and_then(|form| form.pane.view.as_mut())
        else {
            return;
        };
        match view.poll() {
            Ok(events) => {
                let submission = view.pop_submission();
                self.update_webview_focus(events);
                if let Some(result) = submission {
                    let result = result.map_err(|error| {
                        eprintln!("laztty: WebView2 form submission: {error:#}");
                        "The WebView2 form response was invalid or too large".to_owned()
                    });
                    self.finish_form(result);
                }
            }
            Err(error) => self.form_failed(error),
        }
    }

    pub(super) fn form_failed(&mut self, error: anyhow::Error) {
        eprintln!("laztty: WebView2 form: {error:#}");
        self.finish_form(Err("The WebView2 form failed".into()));
    }

    fn finish_form(&mut self, result: std::result::Result<Value, String>) {
        let mounted = self
            .cli_form
            .as_ref()
            .is_some_and(|form| form.pane.view.is_some());
        if mounted {
            self.restore_terminal_focus();
        }
        self.close_registered_form(result);
        if mounted {
            self.place_webview((self.size.0, self.size.1));
            self.webview_parent_moved();
            self.invalidate();
        }
    }

    fn close_registered_form(&mut self, result: std::result::Result<Value, String>) {
        if let Some(form) = self.cli_form.take() {
            if let Some(session) = self.session.session(form.pane.owner) {
                session.remove_inline_anchor(&form.ticket);
            }
            form.close(result);
        }
    }

    pub(super) fn prune_form_panes(&mut self) {
        if self
            .cli_form
            .as_ref()
            .is_some_and(|form| self.session.session(form.pane.owner).is_none())
        {
            self.finish_form(Err("The calling terminal pane closed".into()));
        }
        self.form_listeners
            .retain(|&pane, _| self.session.session(pane).is_some());
    }

    pub(super) fn close_forms(&mut self) {
        self.close_registered_form(Err("The terminal window closed".into()));
        self.form_listeners.clear();
    }
}
