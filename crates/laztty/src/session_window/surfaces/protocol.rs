use super::{AttachedWindow, Id, Page, PageAction, WindowConnection};
use crate::{
    session_wire::{ASSET_REQUESTS, PAGE_CALLS, PagePush, WindowPush},
    webview::{FocusEvent, NativePageEvent},
};
use anyhow::Result;

// Count only live page generations. Dropping a controller also releases
// its share of the attachment budget, even if its replies are still in flight.
#[derive(Default)]
pub(super) struct Requests {
    assets: usize,
    calls: usize,
}

impl Requests {
    fn outstanding<'a>(pages: impl Iterator<Item = &'a Page>) -> Self {
        let mut total = Self::default();
        for page in pages {
            total.assets += page.requests.assets;
            total.calls += page.requests.calls;
        }
        total
    }
}

impl Page {
    fn forward(
        &mut self,
        client: &WindowConnection,
        id: Id,
        event: NativePageEvent,
        total: &mut Requests,
    ) -> Result<()> {
        if let NativePageEvent::Asset { request, url } = event {
            if total.assets < ASSET_REQUESTS
                && self
                    .send(client, id, PageAction::Asset { request, url })
                    .is_ok()
            {
                self.requests.assets += 1;
                total.assets += 1;
            } else {
                self.view
                    .asset_reply(request, String::new(), Vec::new(), 503);
            }
            return Ok(());
        }
        let call = match &event {
            NativePageEvent::Call { page_req, .. } => Some(page_req.clone()),
            _ => None,
        };
        if let Some(req) = call {
            if total.calls < PAGE_CALLS
                && self.send(client, id, PageAction::Protocol(event)).is_ok()
            {
                self.requests.calls += 1;
                total.calls += 1;
            } else {
                self.view.send_page_reply(&req, &Err("overloaded".into()))?;
            }
        } else if let Err(error) = self.send(client, id, PageAction::Protocol(event)) {
            tracing::warn!("send Orzma event: {error:#}");
        }
        Ok(())
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn receive_surfaces(&mut self) {
        // Bound work per wake even when notifications arrive continuously.
        for _ in 0..64 {
            let Some(push) = self.client.take_webview() else {
                if self.client.take_event_gap() {
                    self.resync_pages();
                }
                return;
            };
            let id = (push.pane, push.id);
            if let Err(error) = self.push_surface(id, push) {
                self.surface_failed(id, error);
            }
        }
        if !self.queued.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let _ = self.output_proxy.send_event(super::Wake::Output);
        }
    }

    fn resync_pages(&self) {
        for page in self.visual.surfaces.pages.values() {
            if page.view.page_ready()
                && let Err(error) = page
                    .view
                    .send_page_event("laztty.resync", &serde_json::Value::Null)
            {
                tracing::warn!("request Orzma page resync: {error:#}");
            }
        }
    }

    fn push_surface(&mut self, id: Id, push: WindowPush) -> Result<()> {
        let Some(page) = self
            .visual
            .surfaces
            .pages
            .get_mut(&id)
            .filter(|page| page.generation == push.generation)
        else {
            return Ok(());
        };
        match push.action {
            // Normally consumed by WindowState before dispatch.
            PagePush::Resync => self.resync_pages(),
            PagePush::Asset {
                request,
                mime,
                bytes,
                status,
            } => {
                page.requests.assets = page.requests.assets.saturating_sub(1);
                page.view.asset_reply(request, mime, bytes, status)
            }
            PagePush::Reply { page_req, outcome } => {
                page.requests.calls = page.requests.calls.saturating_sub(1);
                page.view.send_page_reply(&page_req, &outcome)?
            }
            PagePush::Event { event, payload } => {
                if page.view.page_ready() {
                    page.view.send_page_event(&event, &payload)?;
                }
            }
            PagePush::Navigate(navigation) => page.view.navigate(&navigation)?,
            PagePush::ForwardKeys(keys) => page.view.set_forward_keys(&keys),
            PagePush::Closed => {
                self.close_surface(id);
                self.visual.surfaces.failed.insert(id);
            }
            PagePush::Focus(false) => {
                if self.visual.surfaces.focused == Some(id) {
                    self.blur_surface();
                }
            }
            // The host echoes a click's focus notification, possibly before
            // the native GotFocus callback. Do not blur and refocus that page.
            PagePush::Focus(true) if self.visual.surfaces.focused == Some(id) => {}
            PagePush::Focus(true) => {
                // A delayed CLI request must agree with both the presented
                // targets and any newer snapshot waiting to be painted.
                if self.attachment_foreground()
                    && self.show_surfaces()
                    && self.visual.surfaces.accepts(id)
                    && self.scene.as_ref().is_some_and(|scene| {
                        scene.surfaces.iter().any(|surface| {
                            (surface.pane, surface.id) == id
                                && surface.interactive
                                && scene.pane(id.0).is_some_and(|pane| {
                                    pane.frame.webviews.iter().any(|w| w.id == surface.instance)
                                })
                        })
                    })
                {
                    self.focus_surface(id)?;
                } else {
                    let _ = self.visual.surfaces.pages[&id].send(
                        &self.client,
                        id,
                        PageAction::Focus(false),
                    );
                }
            }
        }
        Ok(())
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
            let messages = page.view.drain_protocol_events();
            let native = page.view.has_native_focus();
            for event in events {
                self.apply_surface_focus(id, native, event);
            }
            if let Err(error) = self.forward_surface_events(id, native, messages) {
                self.surface_failed(id, error);
                continue;
            }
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

    fn forward_surface_events(
        &mut self,
        id: Id,
        native: bool,
        messages: Vec<NativePageEvent>,
    ) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut total = Requests::outstanding(self.visual.surfaces.pages.values());
        for message in messages {
            if matches!(message, NativePageEvent::ForwardKey { .. })
                && (!native
                    || self.visual.surfaces.focused != Some(id)
                    || !self.visual.surfaces.accepts(id))
            {
                continue;
            }
            if let Some(page) = self.visual.surfaces.pages.get_mut(&id) {
                page.forward(&self.client, id, message, &mut total)?;
            }
        }
        Ok(())
    }
}
