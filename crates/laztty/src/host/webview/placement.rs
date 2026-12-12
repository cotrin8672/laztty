use super::{WebViewCells, WebViewTarget};
use crate::host::{
    Host,
    split_motion::{PanePixels, SplitFrame},
};
use crate::webview::{Placement, WebView};
use anyhow::Result;
use laztty_core::{InlineAnchor, WebviewPlacement};
use laztty_geometry::{PixelPoint, PixelRect, SurfacePlacement, place_surface};
use laztty_render::GridPlacement;
use laztty_session::{PaneId, PanePlacement, PaneRect};
use laztty_surface::CellSize;
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::Foundation::POINT;

impl WebViewCells {
    pub(super) fn placement(
        &self,
        rect: PaneRect,
        split: Option<&SplitFrame>,
        body: GridPlacement,
        cell_size: (u32, u32),
        overlay_top: u32,
    ) -> Option<Placement> {
        let pane = PanePlacement {
            id: self.owner,
            rect,
        };
        let pixels = PanePixels::displayed(split, pane, body, cell_size);
        placement(
            self.origin,
            self.size,
            cell_size,
            GridPlacement {
                origin: pixels.origin,
                ..body
            },
            pixels.clip?,
            self.displacement,
            overlay_top,
        )
    }
}

impl Host {
    pub(in crate::host) fn place_webview(&mut self, client: (u32, u32)) {
        // The next paint stages the terminal and its HWND-backed overlays in
        // one composition transaction, including the last frame of a split.
        if self.split_transition.is_some() && client.0 > 0 && client.1 > 0 {
            self.invalidate();
            return;
        }
        let mut cells = Vec::new();
        for pane in self.session.visible() {
            let Some(session) = self.session.session(pane.id) else {
                continue;
            };
            let displacement = self.scroll_pixels(pane.id);
            let anchors = session.webview_placements_with_overscan(displacement != 0);
            let form_anchor = self
                .cli_form
                .as_ref()
                .filter(|form| form.pane.owner == pane.id)
                .and_then(|_| self.form_anchor());
            self.append_webview_cells(pane.id, &anchors, form_anchor, displacement, &mut cells);
        }
        self.place_webview_in_cells(client, cells, None);
        self.invalidate();
    }

    pub(in crate::host) fn append_webview_cells(
        &self,
        pane: PaneId,
        anchors: &[WebviewPlacement],
        form_anchor: Option<InlineAnchor>,
        displacement: u32,
        cells: &mut Vec<WebViewCells>,
    ) {
        for anchor in anchors {
            if let Some((id, web)) = self
                .socket_webviews
                .instances
                .get_key_value(anchor.id.as_str())
                && web.pane.owner == pane
            {
                cells.push(WebViewCells {
                    target: WebViewTarget::Socket(id.clone()),
                    owner: pane,
                    origin: (i32::from(anchor.col), anchor.row),
                    displacement,
                    size: CellSize {
                        rows: anchor.rows,
                        cols: anchor.cols,
                    },
                });
            }
        }
        if let Some(form) = self
            .cli_form
            .as_ref()
            .filter(|form| form.pane.owner == pane)
            && form.pane.view.is_some()
            && let Some(InlineAnchor::Positioned { row, col }) = form_anchor
        {
            cells.push(WebViewCells {
                target: WebViewTarget::Form,
                owner: pane,
                origin: (i32::from(col), row),
                displacement,
                size: form.size,
            });
        }
    }

    pub(in crate::host) fn place_webview_in_cells(
        &mut self,
        client: (u32, u32),
        mut cells: Vec<WebViewCells>,
        split: Option<&SplitFrame>,
    ) {
        if self
            .webview
            .as_ref()
            .is_some_and(|web| self.session.session(web.owner).is_none())
        {
            self.forget_webview(&WebViewTarget::Configured);
            self.webview = None;
            self.webview_error = None;
            self.timers.clear_web_assets();
        }
        if self.window.is_minimized() == Some(true) || self.overlay.is_active() {
            cells.clear();
        } else if let (Some(web), Some(config), None) =
            (&self.webview, &self.options.webview, &self.config_error)
            && web.view.is_some()
        {
            cells.push(WebViewCells {
                target: WebViewTarget::Configured,
                owner: web.owner,
                origin: (i32::from(config.column), i32::from(config.row)),
                displacement: 0,
                size: CellSize {
                    rows: config.rows.get(),
                    cols: config.columns.get(),
                },
            });
        }
        if let Some(index) = cells
            .iter()
            .position(|cells| cells.target == WebViewTarget::Form)
        {
            let form = cells.remove(index);
            cells.push(form);
        }
        let body = self.body_grid(client);
        let cell_size = self.renderer.cell_size();
        let overlay_top = self.renderer.chrome_aperture_top();
        let placements: Vec<_> = cells
            .into_iter()
            .filter_map(|cells| {
                let rect = cells.placement(
                    self.session.visible_rect(cells.owner)?,
                    split,
                    body,
                    cell_size,
                    overlay_top,
                )?;
                Some((cells.target, cells.owner, rect))
            })
            .collect();

        for target in self.webview_order.clone() {
            if !placements.iter().any(|(visible, _, _)| *visible == target) {
                self.clear_webview_focus(&target);
                self.clear_webview_pointer(&target);
                if let Err(error) = self.place_webview_target(&target, None) {
                    self.webview_failed(&target, error);
                }
            }
        }
        let mut order = Vec::with_capacity(placements.len());
        for (target, owner, rect) in placements {
            if let WebViewTarget::Socket(id) = &target {
                if let Err(error) = self.start_socket_webview(id) {
                    self.webview_failed(&target, error);
                    continue;
                }
                // A captured press follows its pane through every displayed
                // split frame, including the last step to the settled bounds.
                let pane_moving = split
                    .or(self.presented_split.as_ref())
                    .is_some_and(|frame| frame.pane(owner).is_some());
                if !(pane_moving && self.webview_capture.as_ref() == Some(&target))
                    && self.webview_for(&target).and_then(WebView::placement) != Some(rect)
                {
                    self.clear_webview_pointer(&target);
                }
            }
            if let Err(error) = self.place_webview_target(&target, Some(rect)) {
                self.webview_failed(&target, error);
            } else if self.webview_for(&target).is_some() {
                order.push(target);
            }
        }
        self.set_webview_order(order);
        self.update_socket_compositing();
        if self.window.is_minimized() == Some(true) {
            match self.renderer.commit_composition() {
                Ok(()) => self.publish_webview_hits(),
                Err(error) => tracing::warn!("hide WebView2 visuals: {error}"),
            }
        }
    }

    fn place_webview_target(
        &mut self,
        target: &WebViewTarget,
        rect: Option<Placement>,
    ) -> Result<()> {
        if let Some(view) = self
            .pane_webview_mut(target)
            .and_then(|web| web.view.as_mut())
        {
            view.place(rect)?;
        }
        Ok(())
    }

    fn set_webview_order(&mut self, order: Vec<WebViewTarget>) {
        if self.webview_order == order {
            return;
        }
        let mut ordered = Vec::with_capacity(order.len());
        for target in order {
            if let Some((view, sibling)) = self
                .webview_for(&target)
                .zip(ordered.last().and_then(|below| self.webview_for(below)))
                && let Err(error) = view.place_above(sibling)
            {
                self.webview_failed(&target, error);
                continue;
            }
            ordered.push(target);
        }
        self.webview_order = ordered;
    }

    pub(in crate::host) fn publish_webview_hits(&mut self) {
        // SetBounds/SetClip have already been staged. The order and bounds
        // become the hit-test scene only after the raster's successful commit.
        let mut presented = std::mem::take(&mut self.presented_webviews);
        presented.clear();
        presented.extend(self.webview_order.iter().filter_map(|target| {
            let rect = self.webview_for(target)?.placement()?;
            Some((target.clone(), rect))
        }));
        self.presented_webviews = presented;
    }
}

fn to_rect(rect: PixelRect) -> RECT {
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn to_surface_placement(placement: Placement) -> SurfacePlacement {
    SurfacePlacement {
        bounds: PixelRect {
            left: placement.bounds.left,
            top: placement.bounds.top,
            right: placement.bounds.right,
            bottom: placement.bounds.bottom,
        },
        clip: PixelRect {
            left: placement.clip.left,
            top: placement.clip.top,
            right: placement.clip.right,
            bottom: placement.clip.bottom,
        },
    }
}

pub(super) fn pointer_in_viewport(placement: Placement, point: POINT) -> (POINT, bool) {
    let (point, inside) = laztty_geometry::pointer_in_viewport(
        to_surface_placement(placement),
        PixelPoint {
            x: point.x,
            y: point.y,
        },
    );
    (
        POINT {
            x: point.x,
            y: point.y,
        },
        inside,
    )
}

pub(super) fn placement(
    origin: (i32, i32),
    size: CellSize,
    cell_size: (u32, u32),
    grid: GridPlacement,
    pane_clip: [u32; 4],
    displacement: u32,
    overlay_top: u32,
) -> Option<Placement> {
    let placed = place_surface(
        origin,
        (size.cols, size.rows),
        cell_size,
        grid,
        pane_clip,
        displacement,
        overlay_top,
    )?;
    Some(Placement {
        bounds: to_rect(placed.bounds),
        clip: to_rect(placed.clip),
    })
}
