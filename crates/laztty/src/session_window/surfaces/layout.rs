use super::{AttachedWindow, Id, Scene, Surfaces, WebViewLayer};
use crate::host::split_motion::{PanePixels, SplitFrame};
use laztty_geometry::PixelRect;
use laztty_geometry::{GridPlacement, SurfacePlacement, place_surface, surface::SurfaceOffset};
use laztty_terminal_api::WebviewPlacement;
use std::{collections::HashMap, rc::Rc};

#[derive(Clone)]
pub(in crate::session_window) struct Target {
    pub(super) id: Id,
    pub(super) placement: SurfacePlacement,
    pub(super) zindex: i32,
    pub(super) tiles: Rc<[PixelRect]>,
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

/// Page-local spans stay fixed during fractional scrolling. Both drawing
/// and hit testing apply the outer pane clip separately.
pub(super) fn cell_tiles(anchor: &WebviewPlacement, cell: (u32, u32)) -> Rc<[PixelRect]> {
    if anchor.occupied.is_empty() {
        return Rc::default();
    }
    let mut tiles: Vec<PixelRect> = Vec::new();
    // Merge identical spans across successive rows, including both sides
    // of a rectangular TUI popup.
    let mut previous = vec![None::<usize>; usize::from(anchor.cols)];
    let px =
        |n: u16, step: u32| i32::try_from(u32::from(n).saturating_mul(step)).unwrap_or(i32::MAX);
    for row in 0..anchor.rows {
        let mut col = 0;
        while col < anchor.cols {
            if !anchor.occupies(col, row) {
                col += 1;
                continue;
            }
            let start = col;
            while anchor.occupies(col, row) {
                col += 1;
            }
            let slot = &mut previous[usize::from(start)];
            if let Some(index) = *slot {
                let tile = &mut tiles[index];
                if tile.right == px(col, cell.0) && tile.bottom == px(row, cell.1) {
                    tile.bottom = px(row + 1, cell.1);
                    continue;
                }
            }
            *slot = Some(tiles.len());
            tiles.push(PixelRect {
                left: px(start, cell.0),
                top: px(row, cell.1),
                right: px(col, cell.0),
                bottom: px(row + 1, cell.1),
            });
        }
    }
    tiles.into()
}

fn projected(
    anchor: &WebviewPlacement,
    body: GridPlacement,
    pixels: PanePixels,
    cell: (u32, u32),
    scroll: u32,
    chrome: u32,
) -> Option<SurfacePlacement> {
    place_surface(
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
    )
}

fn stack_order(targets: &mut [Target]) -> Vec<(Id, WebViewLayer)> {
    // Terminal frames already break ties by mount sequence. Stable sorting
    // retains it while interleaving panes.
    targets.sort_by_key(|t| t.zindex);
    targets.iter().map(|t| (t.id, t.layer())).collect()
}

impl Surfaces {
    pub(in crate::session_window) fn stage(&mut self, targets: &mut Vec<Target>) {
        let visible: HashMap<_, _> = targets.iter().map(|t| (t.id, t)).collect();
        for (&id, page) in &mut self.pages {
            if let Err(error) = page
                .view
                .place(visible.get(&id).map(|t| (t.placement, t.tiles.clone())))
            {
                self.errors.push((id, error));
            }
        }
        targets.retain_mut(|t| {
            let Some(view) = self.pages.get(&t.id).map(|p| &p.view) else {
                return false;
            };
            let Some(painted) = view.placement() else {
                return false;
            };
            let clip = painted.clip;
            if !t.tiles.is_empty()
                && !t.tiles.iter().any(|tile| {
                    tile.left < clip.right
                        && tile.right > clip.left
                        && tile.top < clip.bottom
                        && tile.bottom > clip.top
                })
            {
                return false;
            }
            t.placement = painted;
            !view.needs_upload() && !self.errors.iter().any(|(id, _)| *id == t.id)
        });
        let order = stack_order(targets);
        if order == self.order {
            return;
        }
        // Reordering changes the composition tree incrementally. A failure
        // can leave neither the old nor the requested order in effect.
        self.invalidate_order();
        let mut previous = None;
        for &(id, layer) in &order {
            let below = previous
                .filter(|&(_, prior_layer)| prior_layer == layer)
                .map(|(id, _)| id);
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
        }
        if self.errors.is_empty() {
            self.order = order;
        }
    }

    pub(super) fn accepts(&self, id: Id) -> bool {
        self.targets.iter().any(|target| target.id == id)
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
        let chrome = self.visual.renderer.chrome_overlay();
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
                        tiles: cell_tiles(anchor, cell),
                    });
                }
            }
        }
        targets
    }

    pub(in crate::session_window) fn present_surfaces(&mut self, mut targets: Vec<Target>) {
        // The terminal paint can rebuild the device after stage(). Re-stage
        // static pages too, even when CEF never sends another frame.
        let staged = targets.len();
        targets.retain(|t| !self.visual.surfaces.pages[&t.id].view.needs_upload());
        if staged != targets.len() {
            self.window.request_redraw();
        }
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
                page.projected = true;
                if tracing::enabled!(
                    target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,
                    tracing::Level::DEBUG
                ) && let Some(surface) = self
                    .scene
                    .as_ref()
                    .and_then(|scene| scene.surfaces.iter().find(|s| (s.pane, s.id) == target.id))
                {
                    crate::logging::webview_bootstrap(&surface.instance, "gui_presented");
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
            tiles: Rc::default(),
            zindex,
            placement: SurfacePlacement {
                bounds: Default::default(),
                clip: Default::default(),
            },
        });
        use WebViewLayer::*;
        let order = stack_order(&mut targets);
        assert_eq!(
            order,
            [
                ((5, 1), Inline),
                ((5, 3), Inline),
                ((5, 2), Inline),
                ((5, 4), Overlay),
            ]
        );
        targets[2].zindex = 0;
        assert_eq!(stack_order(&mut targets)[2], ((5, 2), Overlay));
    }
}

#[cfg(test)]
mod projection_tests;
