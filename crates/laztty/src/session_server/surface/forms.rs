use super::{Document, HostCommand, Pane, pixels};
use crate::webview::Page;
use laztty_core::{InlineAnchor, TerminalSession};
use laztty_surface::{CellSize, Responder, ServerEvent};
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

pub(super) struct Form {
    pub(super) document: Document,
    owner: u64,
    ticket: String,
    pending: Option<PathBuf>,
    reply: Responder,
}

pub(super) enum Event {
    Request(ServerEvent),
    Deadline(u64),
}

impl Pane {
    pub(super) fn open_form(
        &mut self,
        terminal: &TerminalSession,
        owner: u64,
        html: PathBuf,
        size: CellSize,
        ticket: String,
        reply: Responder,
    ) -> Result<(), String> {
        if self.form.is_some() {
            return Err("A WebView2 form is already open in this pane".into());
        }
        Page::new(&html).map_err(|_| "Could not open the WebView2 form")?;
        if !terminal.register_inline_anchor(&ticket) {
            return Err("Could not register the form's terminal output line".into());
        }
        self.form = Some(Form {
            document: Document::new(Self::next_document(), size, true),
            owner,
            ticket,
            pending: Some(html),
            reply,
        });
        Ok(())
    }

    pub(super) fn advance_form(&mut self, terminal: &TerminalSession) -> bool {
        let Some(form) = self.form.as_mut() else {
            return false;
        };
        if form.pending.is_none() {
            return false;
        }
        match terminal.inline_anchor(&form.ticket) {
            InlineAnchor::Pending => return false,
            InlineAnchor::Retired => self.finish_form(
                terminal,
                Err("The form's terminal output line is unavailable".into()),
            ),
            InlineAnchor::Positioned { .. } | InlineAnchor::Hidden => {
                let Some(path) = form.pending.take() else {
                    return false;
                };
                let id = form.document.id;
                let size = pixels(form.document.size, self.cell);
                if let Err(error) = self.send(HostCommand::Form { id, path, size }) {
                    tracing::warn!("start form: {error:#}");
                    self.finish_form(terminal, Err("Could not start WebView2".into()));
                }
            }
        }
        true
    }

    pub(super) fn disconnect_form(&mut self, terminal: &TerminalSession, owner: u64) {
        if self.form.as_ref().is_some_and(|form| form.owner == owner) {
            self.finish_form(terminal, Err("The form caller disconnected".into()));
        }
    }

    pub(super) fn timeout(&mut self, terminal: &TerminalSession, owner: u64) {
        if self
            .form
            .as_ref()
            .is_some_and(|form| form.owner == owner && form.pending.is_some())
        {
            self.advance_form(terminal);
            if self
                .form
                .as_ref()
                .is_some_and(|form| form.pending.is_some())
            {
                self.finish_form(
                    terminal,
                    Err("Timed out waiting for the form's terminal output marker".into()),
                );
            }
        }
    }

    pub(super) fn finish_form(
        &mut self,
        terminal: &TerminalSession,
        result: Result<Value, String>,
    ) {
        // Taking the responder is the commit point across all attachments.
        if let Some(form) = self.form.take() {
            terminal.remove_inline_anchor(&form.ticket);
            if form.pending.is_none() {
                self.close(form.document.id);
            }
            form.reply.complete(result);
        }
    }
}

// Open is emitted on SurfaceServer's shared Tokio worker. Other events can
// arrive synchronously from the mux, where there is no Tokio context.
pub(super) fn deadline(owner: u64, send: impl FnOnce(Event) + Send + 'static) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        send(Event::Deadline(owner));
    });
}

impl Drop for Pane {
    fn drop(&mut self) {
        if let Some(form) = self.form.take() {
            form.reply
                .complete(Err("The calling terminal pane closed".into()));
        }
        self.listener.pane_closed();
    }
}

#[cfg(test)]
impl super::Surfaces {
    pub(in crate::session_server) fn record_form_input(
        &mut self,
        pane: laztty_session::PaneId,
        terminal: &TerminalSession,
    ) -> (
        std::io::BufReader<std::fs::File>,
        u64,
        std::sync::mpsc::Receiver<HostCommand>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.html");
        std::fs::write(&path, "<input>").unwrap();
        let state = self.0.get_mut(&pane).unwrap();
        let (client, id) = super::tests::request(state, terminal, &path);
        // Substitute the host handoff after the pipe has registered the form.
        // No placement deadline remains once the host owns the document.
        state.form.as_mut().unwrap().pending = None;
        let (host, commands) = super::Host::recording();
        state.host = Some(host);
        (client, id, commands)
    }
}
