use super::{AttachedWindow, Id, PageAction};
use crate::{
    session_wire::{ASSET_REQUESTS, PagePush, WindowPush},
    webview::FocusEvent,
};
use anyhow::Result;

impl AttachedWindow {
    pub(in crate::session_window) fn receive_surfaces(&mut self) {
        // Bound work per wake even when notifications arrive continuously.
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
            } => {
                page.assets = page.assets.saturating_sub(1);
                page.view.asset_reply(request, mime, bytes, status);
            }
            PagePush::Closed => {
                self.close_surface(id);
                self.visual.surfaces.failed.insert(id);
            }
        }
    }

    pub(in crate::session_window) fn poll_surfaces(&mut self) -> Result<()> {
        let ids: Vec<_> = self.visual.surfaces.pages.keys().copied().collect();
        for id in ids {
            let Some(page) = self.visual.surfaces.pages.get_mut(&id) else {
                continue;
            };
            let events = match page.view.poll() {
                Ok(events) => events,
                Err(error) => {
                    self.surface_failed(id, error);
                    continue;
                }
            };
            let shortcuts = page.view.take_shortcuts();
            let requests = page.view.drain_asset_requests();
            let native = page.view.has_native_focus();
            for event in events {
                self.apply_surface_focus(id, native, event);
            }
            self.forward_asset_requests(id, requests);
            for (action, _, _) in shortcuts {
                if self.visual.surfaces.focused != Some(id) || !self.visual.surfaces.focused() {
                    break;
                }
                self.perform(action, None)?;
                self.update_surface_shortcuts();
            }
        }
        self.window.request_redraw();
        Ok(())
    }

    fn apply_surface_focus(&mut self, id: Id, native: bool, event: FocusEvent) {
        let owns_focus = self.visual.surfaces.focused == Some(id);
        match event {
            FocusEvent::GotFocus if native => {
                let allowed = owns_focus && self.visual.surfaces.accepts(id);
                self.visual.surfaces.pages[&id]
                    .view
                    .set_input_focus(allowed);
                if !allowed {
                    self.focus_terminal_hwnd();
                }
            }
            FocusEvent::LostFocus if !native && owns_focus => self.blur_surface(),
            FocusEvent::MoveFocusRequested if owns_focus => self.blur_surface(),
            _ => {}
        }
    }

    fn forward_asset_requests(&mut self, id: Id, requests: Vec<u64>) {
        if requests.is_empty() {
            return;
        }
        let mut outstanding: usize = self.visual.surfaces.pages.values().map(|p| p.assets).sum();
        let Some(page) = self.visual.surfaces.pages.get_mut(&id) else {
            return;
        };
        for request in requests {
            if outstanding < ASSET_REQUESTS
                && page
                    .send(&self.client, id, PageAction::Asset { request })
                    .is_ok()
            {
                page.assets += 1;
                outstanding += 1;
            } else {
                page.view
                    .asset_reply(request, String::new(), Vec::new(), 503);
            }
        }
    }
}
