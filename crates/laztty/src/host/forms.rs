use super::{
    Host, ShortcutState, Wake,
    multiplexer::PaneId,
    socket_webview::SocketRegistration,
    webview::{PaneWebView, WebViewTarget},
};
use crate::webview::{AssetSource, Page, WebView};
use anyhow::Result;
use laztty_core::InlineAnchor;
use laztty_surface::{CellSize, Responder, ServerEvent, SocketHost, SurfaceServer};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use winit::event_loop::EventLoopProxy;

const ANCHOR_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct PaneForms {
    receiver: mpsc::Receiver<ServerEvent>,
    server: SurfaceServer,
    socket_state: Option<(bool, bool)>,
}

impl PaneForms {
    pub(super) fn start(proxy: EventLoopProxy<Wake>) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let server = SurfaceServer::start(move |event| {
            if sender.send(event).is_ok() {
                let _ = proxy.send_event(Wake::FormRequest);
            }
        })?;
        Ok(Self {
            receiver,
            server,
            socket_state: None,
        })
    }

    pub(super) fn child_env(&self) -> Vec<(String, String)> {
        self.server.child_env()
    }

    pub(super) fn socket_host(&self) -> Option<&SocketHost> {
        self.server.socket_host()
    }

    pub(super) fn update_socket_state(&mut self, active: bool, visible: bool) {
        let previous = self.socket_state.replace((active, visible));
        if let Some(socket) = self.socket_host() {
            if previous.map(|(_, visible)| visible) != Some(visible)
                && let Err(error) = socket.set_visible(visible)
            {
                eprintln!("laztty: update socket pane visibility: {error:#}");
            }
            if previous.map(|(active, _)| active) != Some(active)
                && let Err(error) = socket.set_active(active)
            {
                eprintln!("laztty: update socket pane focus: {error:#}");
            }
        }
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
                    self.socket_webview_disconnected(pane, owner);
                }
                ServerEvent::Registered {
                    owner,
                    handle,
                    instance,
                    directory,
                    ready,
                } => {
                    if ready.is_closed() {
                        continue;
                    }
                    let registration = SocketRegistration {
                        pane,
                        owner,
                        asset: directory
                            .map(|directory| Arc::new(AssetSource::Directory(directory))),
                    };
                    ready.complete(self.register_socket_webview(handle, instance, registration));
                }
                ServerEvent::NewInstance {
                    owner,
                    handle,
                    instance,
                    ready,
                } => {
                    if !ready.is_closed() {
                        ready.complete(self.new_socket_instance(pane, owner, &handle, instance));
                    }
                }
                ServerEvent::Mount {
                    owner,
                    instance,
                    rect,
                } => self.mount_socket_webview(pane, owner, &instance, rect),
                ServerEvent::Unmount { owner, instance } => {
                    self.unmount_socket_webview(pane, owner, &instance);
                }
                ServerEvent::Unregister { owner, handle } => {
                    self.unregister_socket_webview(pane, owner, &handle);
                }
                ServerEvent::RemovePlacements { instances } => {
                    if let Some(session) = self.session.session(pane) {
                        for instance in instances {
                            session.unmount_webview(&instance);
                        }
                    }
                    self.drain_socket_placements();
                    self.invalidate();
                }
                ServerEvent::Webview(event) => self.socket_webview_event(pane, event),
                ServerEvent::SelectPane => self.select_socket_pane(pane),
            }
        }
        self.update_socket_compositing();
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
            let view = WebView::start_form(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?;
            ShortcutState::bind_webview(&self.shortcuts, &view);
            Ok(view)
        })();
        match view {
            Ok(view) => {
                self.cli_form.as_mut().unwrap().pane.view = Some(view);
                self.place_webview((self.size.0, self.size.1));
            }
            Err(error) => self.form_failed(error),
        }
    }

    pub(super) fn poll_cli_form(&mut self) -> Result<()> {
        let Some(view) = self
            .cli_form
            .as_mut()
            .and_then(|form| form.pane.view.as_mut())
        else {
            return Ok(());
        };
        let placement = view.placement();
        match view.poll() {
            Ok(events) => {
                let submission = view.pop_submission();
                let shortcuts = view.take_shortcuts();
                if placement != view.placement() {
                    self.invalidate();
                }
                self.update_webview_focus(&WebViewTarget::Form, events);
                self.run_webview_shortcuts(&WebViewTarget::Form, shortcuts)?;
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
        Ok(())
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
            self.forget_webview(&WebViewTarget::Form);
        }
        self.close_registered_form(result);
        if mounted {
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
        self.prune_socket_webview_panes();
        self.form_listeners.retain(|&pane, forms| {
            if self.session.session(pane).is_none() {
                forms.server.pane_closed();
                false
            } else {
                true
            }
        });
    }

    pub(super) fn close_forms(&mut self) {
        self.close_registered_form(Err("The terminal window closed".into()));
        self.close_socket_webviews();
        self.form_listeners.clear();
    }
}
