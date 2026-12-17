use super::{AttachedWindow, Id, PageAction, Scene, Surfaces, WebView, WebViewLayer};
use crate::{
    host::{
        split_motion::{PanePixels, SplitFrame},
        webview::placement::to_rect,
    },
    webview::Placement,
};
use anyhow::Result;
use laztty_geometry::{GridPlacement, place_surface, surface::SurfaceOffset};
use laztty_terminal_api::WebviewPlacement;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::session_window) struct Target {
    pub(super) id: Id,
    pub(super) placement: Placement,
    pub(super) interactive: bool,
    pub(super) zindex: i32,
}

impl Target {
    fn layer(&self) -> WebViewLayer {
        if self.zindex < 0 {
            WebViewLayer::Inline
        } else {
            WebViewLayer::Overlay
        }
    }
}

fn projected(
    anchor: &WebviewPlacement,
    body: GridPlacement,
    pixels: PanePixels,
    cell: (u32, u32),
    scroll: u32,
    chrome: u32,
) -> Option<Placement> {
    let placed = place_surface(
        (anchor.col, anchor.row),
        (anchor.cols, anchor.rows),
        cell,
        GridPlacement {
            origin: pixels.origin,
            ..body
        },
        pixels.clip?,
        if anchor.viewport_fixed { 0 } else { scroll },
        chrome,
        SurfaceOffset {
            own: (anchor.offset_x, anchor.offset_y),
            inherited: (anchor.parent_offset_x, anchor.parent_offset_y),
        },
    )?;
    Some(Placement {
        bounds: to_rect(placed.bounds),
        clip: to_rect(placed.clip),
    })
}

fn stack_order(targets: &mut [Target], configured: bool) -> Vec<(Option<Id>, WebViewLayer)> {
    // Terminal frames already break ties by mount sequence. Stable sorting
    // retains it while interleaving panes. Configured always goes last.
    targets.sort_by_key(|t| t.zindex);
    targets
        .iter()
        .map(|t| (Some(t.id), t.layer()))
        .chain(configured.then_some((None, WebViewLayer::Overlay)))
        .collect()
}

impl Surfaces {
    pub(in crate::session_window) fn stage(
        &mut self,
        targets: &mut Vec<Target>,
        configured: Option<&WebView>,
    ) -> Result<()> {
        let visible: HashMap<_, _> = targets.iter().map(|t| (t.id, t.placement)).collect();
        for (&id, page) in &mut self.pages {
            if let Err(error) = page.view.place(visible.get(&id).copied()) {
                self.errors.push((id, error));
            }
        }
        targets.retain(|t| {
            self.pages
                .get(&t.id)
                .is_some_and(|p| p.view.placement().is_some())
                && !self.errors.iter().any(|(id, _)| *id == t.id)
        });
        let order = stack_order(targets, configured.is_some());
        if order == self.order {
            return Ok(());
        }
        // Reordering changes the composition tree incrementally. A failure
        // (including an early return for the configured view) can leave
        // neither the old nor the requested order in effect.
        self.invalidate_order();
        let mut previous = None;
        for &(id, layer) in &order {
            let below = previous
                .filter(|&(_, prior_layer)| prior_layer == layer)
                .map(|(id, _)| id);
            if let Some(id) = id {
                let result = self.pages[&id].view.set_layer(layer).and_then(|()| {
                    if let Some(below) = below {
                        self.pages[&id].view.place_above(&self.pages[&below].view)?;
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    self.errors.push((id, error));
                    continue;
                }
                previous = Some((id, layer));
            } else if let (Some(view), Some(below)) = (configured, below) {
                view.place_above(&self.pages[&below].view)?;
            }
        }
        if self.errors.is_empty() {
            self.order = order;
        }
        Ok(())
    }

    pub(super) fn accepts(&self, id: Id) -> bool {
        self.targets
            .iter()
            .any(|target| target.id == id && target.interactive)
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn show_surfaces(&self) -> bool {
        !self.modal.is_active() && self.config.error.is_none()
    }

    pub(in crate::session_window) fn surface_targets(
        &self,
        scene: &Scene,
        split: Option<&SplitFrame>,
        scroll: &HashMap<u64, u32>,
    ) -> Vec<Target> {
        let mut targets = Vec::new();
        if self.visual.surfaces.pages.is_empty() {
            return targets;
        }
        let body = self.body_grid();
        let cell = self.visual.renderer.cell_size();
        let chrome = self.visual.renderer.chrome_aperture_top();
        for pane in &scene.panes {
            let pane_id = pane.placement.id;
            let pixels = PanePixels::displayed(split, pane.placement, body, cell);
            let offset = scroll.get(&pane_id).copied().unwrap_or_default();
            let frame = split
                .and_then(|s| s.source_frame(pane_id))
                .unwrap_or(&pane.frame);
            for anchor in &frame.webviews {
                let Some(surface) = scene
                    .surfaces
                    .iter()
                    .find(|s| s.pane == pane_id && s.instance == anchor.id)
                else {
                    continue;
                };
                let id = (pane_id, surface.id);
                if self.visual.surfaces.pages.contains_key(&id)
                    && let Some(placement) = projected(anchor, body, pixels, cell, offset, chrome)
                {
                    targets.push(Target {
                        id,
                        placement,
                        zindex: anchor.zindex,
                        interactive: surface.spec.interactive()
                            && anchor.interactive.unwrap_or(true),
                    });
                }
            }
        }
        targets
    }

    pub(in crate::session_window) fn present_surfaces(&mut self, targets: Vec<Target>) {
        self.visual.surfaces.targets = targets;
        for (id, error) in std::mem::take(&mut self.visual.surfaces.errors) {
            self.surface_failed(id, error);
        }
        if let Some(id) = self.visual.surfaces.focused
            && !self.visual.surfaces.accepts(id)
        {
            self.blur_surface();
        }
        if let Some(id) = self.visual.surfaces.hover
            && !self.visual.surfaces.accepts(id)
        {
            self.surface_leave();
        }
        for target in &self.visual.surfaces.targets {
            let page = self.visual.surfaces.pages.get_mut(&target.id).unwrap();
            if !page.projected {
                match page.send(&self.client, target.id, PageAction::Ready) {
                    Ok(()) => {
                        page.projected = true;
                        if tracing::enabled!(
                            target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                            tracing::Level::DEBUG
                        ) && let Some(surface) = self.scene.as_ref().and_then(|scene| {
                            scene.surfaces.iter().find(|s| (s.pane, s.id) == target.id)
                        }) {
                            crate::logging::webview_bootstrap(&surface.instance, "gui_ready_sent");
                        }
                    }
                    Err(error) => {
                        tracing::warn!("project Orzma WebView2: {error:#}");
                        self.window.request_redraw();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_relative_surface_ignores_scroll_but_tracks_split_and_parent_offset() {
        let mut anchor = WebviewPlacement {
            col: -1,
            row: -1,
            rows: 2,
            cols: 3,
            offset_x: 6,
            offset_y: 2,
            parent_offset_x: 4,
            parent_offset_y: 13,
            viewport_fixed: true,
            ..Default::default()
        };
        let body = GridPlacement {
            origin: (0, 0),
            viewport: (120, 120),
        };
        let pixels = PanePixels {
            origin: (18, 30),
            clip: Some(laztty_geometry::ExtentRect::from_xywh([20, 32, 20, 38])),
        };
        let place =
            |anchor: &WebviewPlacement| projected(anchor, body, pixels, (8, 16), 7, 35).unwrap();
        let fixed = place(&anchor);
        assert_eq!((fixed.bounds.left, fixed.bounds.top), (20, 29));
        assert_eq!((fixed.clip.top, fixed.clip.right), (6, 20));
        anchor.viewport_fixed = false;
        assert_eq!(place(&anchor).bounds.top, 36);
    }

    #[test]
    fn stack_preserves_mount_ties_and_includes_layer_even_if_ids_dont_change() {
        let mut targets = [(4, i32::MAX), (3, -1), (2, -1), (1, -9)].map(|(id, zindex)| Target {
            id: (5, id),
            zindex,
            interactive: true,
            placement: Placement {
                bounds: Default::default(),
                clip: Default::default(),
            },
        });
        use WebViewLayer::*;
        let order = stack_order(&mut targets, true);
        assert_eq!(
            order,
            [
                (Some((5, 1)), Inline),
                (Some((5, 3)), Inline),
                (Some((5, 2)), Inline),
                (Some((5, 4)), Overlay),
                (None, Overlay),
            ]
        );
        targets[2].zindex = 0;
        assert_eq!(stack_order(&mut targets, true)[2], (Some((5, 2)), Overlay));
    }
}
