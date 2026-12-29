//! Every authenticated attachment projects the same terminal-owned offline pages.
mod apc;
mod assets;
mod pages;
#[cfg(test)]
mod tests;

use super::SessionMux;
use crate::session_wire::{PageRequest, Surface};
use anyhow::{Context, Result};
use laztty_core::{Frame, FrameHistory};
use laztty_session::{PaneId, PanePlacement};
use pages::Connection;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct Surfaces {
    attachments: BTreeMap<u64, Attachment>,
}

struct Attachment {
    connection: Arc<Connection>,
    pages: apc::View,
}

impl Surfaces {
    pub fn remove(&mut self, id: PaneId) {
        for attachment in self.attachments.values_mut() {
            attachment.pages.remove_pane(id);
        }
    }

    pub fn retire_hidden(&mut self, view: u64, dirty: &[PaneId], mux: &SessionMux) {
        if let Some(attachment) = self.attachments.get_mut(&view) {
            attachment.pages.retire_hidden(dirty, |pane, instance| {
                mux.terminal(pane)
                    .and_then(|terminal| terminal.apc_document(instance))
                    .is_some()
            });
        }
    }

    pub fn subscribe(&mut self, id: u64, push: super::window::PushSink) {
        self.attachments.entry(id).or_insert_with(|| Attachment {
            connection: Arc::new(Connection::new(push)),
            pages: apc::View::default(),
        });
    }

    pub fn detach(&mut self, id: u64) {
        self.attachments.remove(&id);
    }

    // Frame geometry is usable only together with an attachment's asset route.
    pub fn snapshot(
        &mut self,
        view: u64,
        panes: &mut [(PanePlacement, Frame, FrameHistory)],
        mux: &SessionMux,
    ) -> Vec<Surface> {
        let Some(attachment) = self.attachments.get_mut(&view) else {
            for (_, frame, _) in panes {
                frame.webviews.clear();
            }
            return Vec::new();
        };
        let pages = &mut attachment.pages;
        pages.begin_snapshot(|pane, instance| {
            mux.terminal(pane)
                .and_then(|terminal| terminal.apc_document(instance))
                .is_some()
        });
        let mut output = Vec::new();
        for (placement, frame, _) in panes {
            let terminal = mux.terminal(placement.id);
            frame.webviews.retain(|p| {
                terminal
                    .and_then(|terminal| terminal.apc_document(&p.id))
                    .is_some_and(|doc| pages.project(placement.id, p, &doc, &mut output))
            });
        }
        output
    }

    pub fn request(&mut self, view: u64, request: PageRequest, mux: &SessionMux) -> Result<()> {
        let attachment = self
            .attachments
            .get_mut(&view)
            .context("WebView delivery disabled")?;
        attachment
            .pages
            .request(&attachment.connection, &request, |pane, instance| {
                mux.terminal(pane)
                    .and_then(|terminal| terminal.apc_document(instance))
            });
        Ok(())
    }
}
