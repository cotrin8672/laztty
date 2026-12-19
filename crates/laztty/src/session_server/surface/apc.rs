//! Projection for terminal-owned documents. This path never constructs a
//! socket registration or grants a document any command or bridge capability.
use super::{
    assets::AssetSource,
    pages::{Connection, Slot},
};
use crate::session_wire::{PageAction, PageRequest, Surface};
use laztty_core::{ApcDocument, WebviewPlacement};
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
    pub(super) fn remove_pane(&mut self, pane: u64) {
        self.pages.retain(|(id, _), _| *id != pane);
    }

    pub(super) fn begin_snapshot(&mut self, mut has_document: impl FnMut(u64, &str) -> bool) {
        self.pages.retain(|(pane, instance), page| {
            page.visible = false;
            has_document(*pane, instance)
        });
    }

    pub(super) fn project(
        &mut self,
        pane: u64,
        placement: &WebviewPlacement,
        document: &ApcDocument,
        output: &mut Vec<Surface>,
    ) -> bool {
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
                crate::logging::webview_bootstrap(&placement.id, "apc_server_projected");
                Page {
                    id: (1 << 63) | self.next,
                    visible: false,
                    slot: Slot::default(),
                }
            });
        page.visible = true;
        let interactive = placement.interactive.unwrap_or(true);
        let handle = document_handle(&placement.id);
        let url = document_url(&handle, document.svg());
        let spec = MountSpec::new(
            handle.into(),
            url,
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
        document_at: impl FnOnce(u64, &str) -> Option<Arc<ApcDocument>>,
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
                if let Some(document) = document_at(*pane, instance)
                    && page.slot.bind_offline(subscriber, request)
                {
                    let source = Arc::new(AssetSource::Apc(document));
                    page.slot.asset(
                        Some(&source),
                        &document_handle(instance),
                        *asset,
                        url.clone(),
                    );
                }
            }
            // Native focus transitions stay inside the attachment, and no
            // application command or event is routed back to the PTY.
            _ => {}
        }
        true
    }
}

fn document_handle(instance: &str) -> String {
    // Authority-form WebView2 URLs parse an all-numeric host as an IPv4
    // number. Low-valued 32-digit placement tickets need a DNS-label prefix.
    format!("apc-{instance}")
}

pub(super) fn document_url(handle: &str, svg: bool) -> String {
    let extension = if svg { "svg" } else { "html" };
    format!("orzma://{handle}/index.{extension}")
}
