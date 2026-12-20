//! Per-attachment WebView2 controllers. Snapshots carry registration and layout,
//! while only a successfully presented frame can publish new input targets.
mod input;
mod layout;
mod protocol;

use super::{AttachedWindow, Scene, Wake, hwnd};
use crate::{
    keyboard::ShortcutState,
    session_client::WindowConnection,
    session_wire::{PageAction, PageRequest, Surface},
    webview::{SshEnvironment, WebView},
};
use anyhow::Result;
use layout::Target;
use laztty_render::WebViewLayer;
use std::collections::{HashMap, HashSet};

type Id = (u64, u64);

struct Page {
    generation: u64,
    view: WebView,
    projected: bool,
    requests: protocol::Requests,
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
    // Drop every controller before releasing this attach's environment.
    pages: HashMap<Id, Page>,
    ssh: Option<SshEnvironment>,
    asked: bool,
    generation: u64,
    failed: HashSet<Id>,
    errors: Vec<(Id, anyhow::Error)>,
    order: Vec<(Option<Id>, WebViewLayer)>,
    targets: Vec<Target>,
    hover: Option<Id>,
    focused: Option<Id>,
    buttons: u32,
}

impl Surfaces {
    pub(super) fn should_offer_legacy(&self, scene: &Scene, remote: bool) -> bool {
        remote && scene.legacy_webview_offer && !self.asked
    }

    pub fn cancel_pointer_on_host_blur(&self, handoff: bool) -> bool {
        !handoff && !self.captured()
    }

    fn captured(&self) -> bool {
        self.buttons != 0 && self.focused.is_some()
    }

    pub fn focused(&self) -> bool {
        self.focused
            .and_then(|id| self.pages.get(&id))
            .is_some_and(|page| page.view.has_native_focus())
    }

    pub fn invalidate_order(&mut self) {
        self.order.clear();
    }

    pub fn parent_moved(&self) {
        for page in self.pages.values() {
            if let Err(error) = page.view.parent_moved() {
                tracing::warn!("move Orzma WebView2: {error:#}");
            }
        }
    }
}

impl AttachedWindow {
    pub(super) fn allow_surfaces(&mut self) -> Result<()> {
        if self.displayed_layout.is_none()
            || !self.scene.as_ref().is_some_and(|scene| {
                self.visual
                    .surfaces
                    .should_offer_legacy(scene, self.client.is_remote())
            })
        {
            return Ok(());
        }
        self.visual.surfaces.asked = true;
        // Only a visible v1 placement offers legacy consent. APC needs no dialog.
        if self.window.is_visible() == Some(false) {
            self.window.set_visible(true);
        }
        self.release_keys();
        if super::consent::ask(hwnd(&self.window)?) {
            match self.client.enable_webviews() {
                Ok(()) => self.visual.surfaces.ssh = Some(SshEnvironment::default()),
                Err(error) => self.show_notice(format!("Enable shared WebViews: {error:#}")),
            }
        }
        Ok(())
    }

    pub(super) fn sync_surfaces(&mut self, next: &Scene) {
        let legacy_allowed = !self.client.is_remote() || self.visual.surfaces.ssh.is_some();
        let mounted: HashSet<_> = next.surfaces.iter().map(|s| (s.pane, s.id)).collect();
        let removed: Vec<_> = self
            .visual
            .surfaces
            .pages
            .keys()
            .copied()
            .filter(|id| !mounted.contains(id))
            .collect();
        for id in removed {
            self.close_surface(id);
        }
        self.visual
            .surfaces
            .failed
            .retain(|id| mounted.contains(id));
        for surface in &next.surfaces {
            let id = (surface.pane, surface.id);
            if (!surface.apc_offline && !legacy_allowed)
                || self.visual.surfaces.pages.contains_key(&id)
                || self.visual.surfaces.failed.contains(&id)
                || !next.pane(surface.pane).is_some_and(|pane| {
                    pane.frame.webviews.iter().any(|w| w.id == surface.instance)
                })
            {
                continue;
            }
            if let Err(error) = self.open_surface(id, surface) {
                self.surface_failed(id, error);
            }
        }
    }

    fn open_surface(&mut self, id: Id, surface: &Surface) -> Result<()> {
        let overlay = self.visual.renderer.add_terminal_webview()?;
        let proxy = self.output_proxy.clone();
        let view = WebView::start_session(
            hwnd(&self.window)?,
            overlay,
            surface,
            self.client.is_remote(),
            self.visual.surfaces.ssh.as_ref(),
            move || {
                let _ = proxy.send_event(Wake::WebView);
            },
        )?;
        ShortcutState::bind_webview(&self.shortcut, &view);
        self.visual.surfaces.generation += 1;
        self.visual.surfaces.pages.insert(
            id,
            Page {
                generation: self.visual.surfaces.generation,
                view,
                projected: false,
                requests: protocol::Requests::default(),
            },
        );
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
        }
    }

    fn surface_failed(&mut self, id: Id, error: anyhow::Error) {
        self.close_surface(id);
        self.visual.surfaces.failed.insert(id);
        tracing::warn!(?id, "Orzma WebView2: {error:#}");
        self.show_notice(format!("Orzma WebView2: {}", error.root_cause()));
    }

    pub(super) fn update_surface_shortcuts(&self) {
        let shortcuts = self.shortcut.borrow().printable_shortcuts();
        for page in self.visual.surfaces.pages.values() {
            page.view.set_modal_shortcuts(&shortcuts);
        }
    }

    pub(super) fn hide_surfaces(&mut self) {
        self.surface_cancel_drag();
        self.visual.surfaces.targets.clear();
        for page in self.visual.surfaces.pages.values_mut() {
            if let Err(error) = page.view.place(None) {
                tracing::warn!("hide Orzma WebView2: {error:#}");
            }
        }
    }
}
