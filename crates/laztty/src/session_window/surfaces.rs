//! Per-attachment browser pages. Snapshots carry registration and layout,
//! while only a successfully presented frame can publish new input targets.
mod input;
mod layout;
mod protocol;

use super::{AttachedWindow, Scene, Wake};
use crate::{
    session_client::WindowConnection,
    session_wire::{PageAction, PageRequest, Surface},
    webview::{Broker, WebView},
};
use anyhow::Result;
use layout::Target;
use laztty_render::WebViewLayer;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

type Id = (u64, u64);

struct Page {
    generation: u64,
    view: WebView,
    projected: bool,
}

impl Page {
    fn send(&self, client: &WindowConnection, (pane, id): Id, action: PageAction) -> Result<()> {
        client.webview(PageRequest {
            pane,
            id,
            generation: self.generation,
            action,
        })
    }
}

#[derive(Default)]
pub(super) struct Surfaces {
    pages: HashMap<Id, Page>,
    broker: Option<Broker>,
    // A prewarmed host is pinned until first use. Only an actual last
    // page removal starts the optional reuse interval.
    idle_since: Option<Instant>,
    pub(super) pressed: super::keyboard::PageKeys,
    generation: u64,
    failed: HashSet<Id>,
    errors: Vec<(Id, anyhow::Error)>,
    order: Vec<(Id, WebViewLayer)>,
    targets: Vec<Target>,
    hover: Option<Id>,
    focused: Option<Id>,
    buttons: u32,
}

impl Surfaces {
    pub(super) fn new(broker: Option<Broker>) -> Self {
        Self {
            broker,
            ..Self::default()
        }
    }

    pub(super) fn browser_timer(&mut self, now: Instant, seconds: Option<u16>) -> Option<Instant> {
        let since = self.idle_since?;
        // Keep the original close time even without a deadline: a config
        // reload can add a limit to an already idle host.
        let deadline = since + Duration::from_secs(u64::from(seconds?));
        if now < deadline {
            return Some(deadline);
        }
        self.idle_since = None;
        self.broker = None;
        None
    }

    fn discard_failed_standby(&mut self) {
        if self.pages.is_empty() && self.broker.as_ref().is_some_and(Broker::exited) {
            self.idle_since = None;
            self.broker = None;
        }
    }

    pub(super) fn captured(&self) -> bool {
        self.buttons != 0 && self.focused.is_some()
    }

    pub fn focused(&self) -> bool {
        self.focused_view().is_some()
    }
    pub(super) fn focused_view(&self) -> Option<&WebView> {
        self.focused
            .and_then(|id| self.pages.get(&id))
            .map(|page| &page.view)
    }

    pub fn invalidate_order(&mut self) {
        self.order.clear();
    }
}

impl AttachedWindow {
    pub(crate) fn start_browser(proxy: &winit::event_loop::EventLoopProxy<Wake>) -> Broker {
        let proxy = proxy.clone();
        Broker::start(move || {
            let _ = proxy.send_event(Wake::WebView);
        })
    }

    pub(super) fn sync_surfaces(&mut self, next: &Scene) {
        // Every delivered surface uses the same fail-closed offline controller,
        // including a surface from an authenticated SSH-share attachment.
        let mounted: HashSet<_> = next.surfaces.iter().map(|s| (s.pane, s.id)).collect();
        let mut removed: Vec<_> = self
            .visual
            .surfaces
            .pages
            .keys()
            .copied()
            .filter(|id| !mounted.contains(id))
            .collect();
        // The last removal decides whether the host is reusable. A batch
        // that painted any page must not depend on HashMap iteration order.
        removed.sort_unstable_by_key(|id| self.visual.surfaces.pages[id].view.has_painted());
        for id in removed {
            self.close_surface(id);
        }
        self.visual
            .surfaces
            .failed
            .retain(|id| mounted.contains(id));
        let visible: HashSet<_> = next
            .surfaces
            .iter()
            .filter(|surface| {
                next.pane(surface.pane).is_some_and(|pane| {
                    pane.frame.webviews.iter().any(|w| w.id == surface.instance)
                })
            })
            .map(|surface| (surface.pane, surface.id))
            .collect();
        for surface in &next.surfaces {
            let id = (surface.pane, surface.id);
            if self.visual.surfaces.pages.contains_key(&id)
                || self.visual.surfaces.failed.contains(&id)
                || !visible.contains(&id)
            {
                continue;
            }
            if self.visual.surfaces.pages.len() >= laztty_webview_protocol::MAX_PAGES {
                let Some((&victim, _)) = self
                    .visual
                    .surfaces
                    .pages
                    .iter()
                    .filter(|(id, _)| !visible.contains(*id))
                    .min_by_key(|(_, page)| page.generation)
                else {
                    break;
                };
                self.close_surface(victim);
            }
            if let Err(error) = self.open_surface(id, surface) {
                self.surface_failed(id, error);
            }
        }
    }

    fn open_surface(&mut self, id: Id, surface: &Surface) -> Result<()> {
        let overlay = self.visual.renderer.add_terminal_webview()?;
        self.visual.surfaces.discard_failed_standby();
        // The open event can precede the timer after a delayed wake.
        self.visual
            .surfaces
            .browser_timer(Instant::now(), self.options.webview_keep_alive_seconds);
        let broker = self
            .visual
            .surfaces
            .broker
            .get_or_insert_with(|| Self::start_browser(&self.output_proxy));
        self.visual.surfaces.generation += 1;
        let generation = self.visual.surfaces.generation;
        let view = WebView::new(broker.clone(), generation, overlay, surface)?;
        let page = Page {
            generation,
            view,
            projected: false,
        };
        page.send(
            &self.client,
            id,
            PageAction::Asset {
                request: generation,
            },
        )?;
        self.visual.surfaces.idle_since = None;
        self.visual.surfaces.pages.insert(id, page);
        crate::logging::webview_bootstrap(&surface.instance, "gui_controller_requested");
        Ok(())
    }

    fn close_surface(&mut self, id: Id) {
        if self.visual.surfaces.focused == Some(id) {
            self.blur_surface();
        }
        if self.visual.surfaces.hover == Some(id) {
            self.surface_leave();
        }
        self.visual
            .surfaces
            .targets
            .retain(|target| target.id != id);
        if let Some(page) = self.visual.surfaces.pages.remove(&id) {
            let _ = page.send(&self.client, id, PageAction::Closed);
            self.visual.surfaces.invalidate_order();
            self.window.request_redraw();
            if self.visual.surfaces.pages.is_empty() {
                // Do not repeatedly reuse a stalled host if a page never painted.
                if page.view.has_painted() && self.options.webview_keep_alive_seconds != Some(0) {
                    self.visual.surfaces.idle_since = Some(Instant::now());
                } else {
                    self.visual.surfaces.broker = None;
                }
            }
        }
    }

    fn surface_failed(&mut self, id: Id, error: anyhow::Error) {
        self.close_surface(id);
        if self.visual.surfaces.pages.is_empty() {
            self.visual.surfaces.broker = None;
            self.visual.surfaces.idle_since = None;
        }
        self.visual.surfaces.failed.insert(id);
        tracing::warn!(?id, "Orzma CEF: {error:#}");
        self.show_notice(format!("Orzma CEF: {}", error.root_cause()));
    }

    pub(super) fn hide_surfaces(&mut self) {
        self.surface_cancel_drag();
        self.visual.surfaces.targets.clear();
        for page in self.visual.surfaces.pages.values_mut() {
            if let Err(error) = page.view.place(None) {
                tracing::warn!("hide Orzma CEF: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloading_retention_uses_the_original_close_time() {
        let closed = Instant::now();
        let later = closed + Duration::from_secs(600);
        let mut surfaces = Surfaces {
            idle_since: Some(closed),
            ..Surfaces::default()
        };
        assert_eq!(
            surfaces.browser_timer(closed, Some(30)),
            Some(closed + Duration::from_secs(30))
        );
        assert_eq!(surfaces.browser_timer(later, None), None);
        assert_eq!(surfaces.idle_since, Some(closed));
        assert_eq!(surfaces.browser_timer(later, Some(300)), None);
        assert_eq!(surfaces.idle_since, None);
    }
}
