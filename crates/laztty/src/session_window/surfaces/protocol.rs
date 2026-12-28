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
                self.close_surface(id);
                self.visual.surfaces.failed.insert(id);
            }
        }
    }

    pub(in crate::session_window) fn poll_surfaces(&mut self) -> Result<()> {
        let ids: Vec<_> = self.visual.surfaces.pages.keys().copied().collect();
        for id in ids {
            if let Some(page) = self.visual.surfaces.pages.get_mut(&id)
                && let Err(error) = page.view.poll()
            {
                self.surface_failed(id, error);
            }
        }
        self.window.request_redraw();
        Ok(())
    }
}
