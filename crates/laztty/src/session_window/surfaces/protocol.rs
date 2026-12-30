use super::{AttachedWindow, Id};
use crate::session_wire::{PagePush, WindowPush};
use anyhow::Result;

impl AttachedWindow {
    pub(in crate::session_window) fn receive_surfaces(&mut self) {
        for _ in 0..64 {
            let Some(push) = self.client.take_webview() else {
                return;
            };
            self.push_surface((push.pane, push.id), push);
        }
        if !self.queued.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let _ = self.output_proxy.send_event(super::Wake::Output);
        }
    }

    fn push_surface(&mut self, id: Id, push: WindowPush) {
        let Some(page) = self
            .visual
            .surfaces
            .pages
            .get_mut(&id)
            .filter(|page| page.generation == push.generation)
        else {
            return;
        };
        match push.action {
            PagePush::Asset {
                request,
                mime,
                bytes,
                status,
            } if request == page.generation => {
                if let Err(error) = page.view.asset_reply(&mime, bytes, status) {
                    self.surface_failed(id, error);
                }
            }
            PagePush::Asset { .. } => {}
            PagePush::Closed => {
                tracing::debug!(target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                    page = page.generation, hidden = page.hidden_since.is_some(), "CEF document removed");
                self.close_surface(id);
                self.visual.surfaces.failed.insert(id);
            }
        }
    }

    pub(in crate::session_window) fn poll_surfaces(&mut self) -> Result<()> {
        self.visual.surfaces.discard_failed_standby();
        // Never commit a pending layout or a partially presented terminal frame
        // separately from its hit targets. Only pixels may change on this path.
        let mut pixels_only = !self.retrying_present && !self.visual.renderer.composition_pending();
        let ids: Vec<_> = self.visual.surfaces.pages.keys().copied().collect();
        for id in ids {
            let Some(page) = self.visual.surfaces.pages.get_mut(&id) else {
                continue;
            };
            let before = page.view.placement();
            // A hidden texture lost on a device reset can be uploaded only
            // when it is shown again. Keep draining its broker replies.
            pixels_only &= before.is_none() || !page.view.needs_upload();
            if let Err(error) = page.view.poll() {
                pixels_only = false;
                self.surface_failed(id, error);
            } else {
                pixels_only &= before == page.view.placement();
            }
        }
        if !pixels_only || !self.visual.renderer.try_commit_overlay() {
            self.window.request_redraw();
        }
        Ok(())
    }
}
