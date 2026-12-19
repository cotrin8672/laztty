//! Projection for terminal-owned documents. This path never constructs a
//! socket registration or grants a document any command or bridge capability.
use super::{
    SessionMux,
    assets::AssetSource,
    pages::{Connection, Slot},
};
use crate::session_wire::{PageAction, PageRequest, Surface};
use laztty_core::{TerminalSession, WebviewPlacement};
use laztty_surface::{MountSpec, PlacementSize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct View {
    next: u64,
    pages: BTreeMap<(u64, String), Page>,
}

struct Page {
    id: u64,
    visible: bool,
    slot: Slot,
}

impl View {
    pub(super) fn begin_snapshot(&mut self, mux: &SessionMux) {
        self.pages.retain(|(pane, instance), page| {
            page.visible = false;
            mux.terminal(*pane)
                .and_then(|terminal| terminal.apc_document(instance))
                .is_some()
        });
    }

    pub(super) fn project(
        &mut self,
        terminal: &TerminalSession,
        pane: u64,
        placement: &WebviewPlacement,
        output: &mut Vec<Surface>,
    ) -> bool {
        let Some(document) = terminal.apc_document(&placement.id) else {
            return false;
        };
        if placement.zindex >= 0 {
            return false;
        }
        let page = self
            .pages
            .entry((pane, placement.id.clone()))
            .or_insert_with(|| {
                self.next = self
                    .next
                    .checked_add(1)
                    .expect("surface identifier space exhausted");
                Page {
                    id: (1 << 63) | self.next,
                    visible: false,
                    slot: Slot::default(),
                }
            });
        page.visible = true;
        let interactive = placement.interactive.unwrap_or(true);
        let spec = MountSpec::new(
            placement.id.as_str().into(),
            document_url(&placement.id, document.svg()),
            PlacementSize {
                rows: placement.rows,
                cols: placement.cols,
            },
        )
        .with_interactive(interactive)
        .with_bridge(false);
        output.push(Surface {
            pane,
            id: page.id,
            instance: placement.id.clone(),
            apc_offline: true,
            spec,
            interactive,
            url: None,
            keys: Vec::new(),
        });
        true
    }

    pub(super) fn request(
        &mut self,
        subscriber: &Arc<Connection>,
        request: &PageRequest,
        mux: &SessionMux,
    ) -> bool {
        let Some(((pane, instance), page)) = self
            .pages
            .iter_mut()
            .find(|((pane, _), page)| *pane == request.pane && page.id == request.id)
        else {
            return false;
        };
        match &request.action {
            PageAction::Closed => page.slot.close_offline(request.generation),
            PageAction::Asset {
                request: asset,
                url,
            } if page.visible => {
                if let Some(document) = mux
                    .terminal(*pane)
                    .and_then(|terminal| terminal.apc_document(instance))
                    && page.slot.bind_offline(subscriber, request)
                {
                    let source = Arc::new(AssetSource::Apc(document));
                    page.slot
                        .asset(Some(&source), instance, *asset, url.clone());
                }
            }
            // Native focus transitions stay inside the attachment, and no
            // application command or event is routed back to the PTY.
            _ => {}
        }
        true
    }
}

pub(super) fn document_url(instance: &str, svg: bool) -> String {
    let extension = if svg { "svg" } else { "html" };
    format!("orzma://{instance}/index.{extension}")
}
