use super::{Host, Wake, multiplexer::PaneId, webview::PaneWebView};
use crate::webview::{Page, WebView};
use anyhow::Result;
use laztty_surface::{CellRect, Responder, ServerEvent, SurfaceServer};
use serde_json::Value;
use std::{path::PathBuf, sync::mpsc};
use winit::event_loop::EventLoopProxy;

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
    pub(super) rect: CellRect,
    connection: u64,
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
                    rect,
                    reply,
                } => {
                    self.open_cli_form(pane, owner, html, rect, reply);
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

    fn open_cli_form(
        &mut self,
        pane: PaneId,
        connection: u64,
        html: PathBuf,
        rect: CellRect,
        reply: Responder,
    ) {
        if self.session.session(pane).is_none() {
            reply.complete(Err("The calling terminal pane closed".into()));
            return;
        }
        if self.cli_form.is_some() {
            reply.complete(Err("A WebView2 form is already open in this window".into()));
            return;
        }
        let view = (|| -> Result<WebView> {
            let page = Page::new(&html)?;
            let overlay = self.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            WebView::start_form(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })
        })();
        match view {
            Ok(view) => {
                self.pause_configured_webview();
                self.cli_form = Some(CliForm {
                    pane: PaneWebView::form(pane, view),
                    rect,
                    connection,
                    reply,
                });
                self.place_webview((self.size.0, self.size.1));
            }
            Err(error) => {
                eprintln!("laztty: open WebView2 form: {error:#}");
                reply.complete(Err("Could not open the WebView2 form".into()));
            }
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
        self.restore_terminal_focus();
        if let Some(form) = self.cli_form.take() {
            form.close(result);
        }
        self.place_webview((self.size.0, self.size.1));
        self.webview_parent_moved();
        self.invalidate();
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
        if let Some(form) = self.cli_form.take() {
            form.close(Err("The terminal window closed".into()));
        }
        self.form_listeners.clear();
    }
}
