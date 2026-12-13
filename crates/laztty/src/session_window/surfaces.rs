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
            || !self.client.is_remote()
            || std::mem::replace(&mut self.surfaces.asked, true)
        {
            return Ok(());
        }
        // The owner must be visible before opening its modal consent dialog.
        if self.window.is_visible() == Some(false) {
            self.window.set_visible(true);
        }
        if self.confirm_dialog(
                "Allow this shared SSH session to run HTML and JavaScript in WebView2 on this PC?\n\n\
                 Only allow a trusted session. This applies to all its shared pages for this attachment. \
                 Choose No to continue with the terminal only.",
            )?
        {
            match self.client.enable_webviews() {
                Ok(()) => self.surfaces.ssh = Some(SshEnvironment::default()),
                Err(error) => self.show_notice(format!("Enable shared WebViews: {error:#}")),
            }
        }
        Ok(())
    }

    pub(super) fn sync_surfaces(&mut self, next: &Scene) {
        if self.client.is_remote() && self.surfaces.ssh.is_none() {
            return;
        }
        let mounted: HashSet<_> = next.surfaces.iter().map(|s| (s.pane, s.id)).collect();
        let removed: Vec<_> = self
            .surfaces
            .pages
            .keys()
            .copied()
            .filter(|id| !mounted.contains(id))
            .collect();
        for id in removed {
            self.close_surface(id);
        }
        self.surfaces.failed.retain(|id| mounted.contains(id));
        for surface in &next.surfaces {
            let id = (surface.pane, surface.id);
            if self.surfaces.pages.contains_key(&id)
                || self.surfaces.failed.contains(&id)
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
        let overlay = self.renderer.add_terminal_webview()?;
        let proxy = self.output_proxy.clone();
        let view = WebView::start_session(
            hwnd(&self.window)?,
            overlay,
            surface,
            self.surfaces.ssh.as_ref(),
            move || {
                let _ = proxy.send_event(Wake::WebView);
            },
        )?;
        ShortcutState::bind_webview(&self.shortcut, &view);
        self.surfaces.generation += 1;
        self.surfaces.pages.insert(
            id,
            Page {
                generation: self.surfaces.generation,
                view,
                projected: false,
            },
        );
        Ok(())
    }

    fn close_surface(&mut self, id: Id) {
        if self.surfaces.focused == Some(id) {
            self.blur_surface();
        }
        if self.surfaces.hover == Some(id) {
            self.surface_leave();
        }
        self.surfaces.targets.retain(|target| target.id != id);
        if let Some(page) = self.surfaces.pages.remove(&id) {
            let _ = page.send(&self.client, id, PageAction::Closed);
            self.surfaces.invalidate_order();
            self.window.request_redraw();
        }
    }

    fn surface_failed(&mut self, id: Id, error: anyhow::Error) {
        self.close_surface(id);
        self.surfaces.failed.insert(id);
        tracing::warn!(?id, "Orzma WebView2: {error:#}");
        self.show_notice(format!("Orzma WebView2: {}", error.root_cause()));
    }

    pub(super) fn update_surface_shortcuts(&self) {
        let shortcuts = self.shortcut.borrow().printable_shortcuts();
        for page in self.surfaces.pages.values() {
            page.view.set_modal_shortcuts(&shortcuts);
        }
    }

    pub(super) fn hide_surfaces(&mut self) {
        self.surface_cancel_drag();
        self.surfaces.targets.clear();
        for page in self.surfaces.pages.values_mut() {
            if let Err(error) = page.view.place(None) {
                tracing::warn!("hide Orzma WebView2: {error:#}");
            }
        }
    }
}
