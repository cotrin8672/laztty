//! Projection for terminal-owned documents. This path never constructs a
//! socket registration or grants a document any command or bridge capability.
use super::pages::{Connection, Slot};
use crate::session_wire::{MountSpec, PageAction, PageRequest, Surface};
use laztty_core::{ApcDocument, WebviewPlacement};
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

    // A hidden tab can delete a document without changing the visible
    // snapshot. Dropping its bound slot emits the existing Closed push.
    pub(super) fn retire_hidden(
        &mut self,
        dirty: &[u64],
        mut exists: impl FnMut(u64, &str) -> bool,
    ) {
        self.pages.retain(|(pane, instance), page| {
            page.visible
                || !page.slot.is_bound()
                || !dirty.contains(pane)
                || exists(*pane, instance)
        });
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
        output.push(Surface {
            pane,
            id: page.id,
            instance: placement.id.clone(),
            spec: MountSpec {
                // Prefix numeric placement identifiers so browser URL parsers
                // do not interpret the host as an IPv4 address.
                handle: format!("apc-{}", placement.id),
                svg: document.svg(),
            },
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
        match request.action {
            PageAction::Closed => page.slot.close(request.generation),
            PageAction::Asset { request: asset } if page.visible => {
                if let Some(document) = document_at(*pane, instance)
                    && page.slot.bind(subscriber, request)
                {
                    page.slot.asset(document, asset);
                }
            }
            PageAction::Asset { .. } => {}
        }
        true
    }
}
