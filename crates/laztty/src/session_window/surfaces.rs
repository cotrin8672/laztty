//! Shared WebViews use the terminal image path for composition. Keep hit
//! targets from the last successful present, including its fractional scroll.
mod bitmap;
mod input;

use super::{AttachedWindow, scene::Scene};
use crate::{
    host::{
        split_motion::{PanePixels, SplitFrame},
        webview::placement::placement,
    },
    session_wire::Surface,
    webview::Placement,
};
use laztty_core::{Frame, Image, ImageLayer, ImagePlacement, InlineAnchor};
use laztty_render::GridPlacement;
use std::collections::HashMap;
use winit::dpi::{PhysicalPosition, PhysicalSize};

pub(super) use bitmap::decode;

pub(super) struct Decoded {
    wire: Surface,
    image: Image,
}
type Id = (u64, u64);

#[derive(Clone, Copy)]
pub(super) struct Target {
    id: Id,
    form: bool,
    placement: Placement,
    size: (u32, u32),
    caret: Option<[i32; 2]>,
    focused: bool,
}

#[derive(Default)]
pub(super) struct Surfaces {
    targets: Vec<Target>,
    focused: Option<Id>,
    hover: Option<Id>,
    buttons: u32,
    composing: bool,
}

impl Decoded {
    pub fn pane(&self) -> u64 {
        self.wire.pane
    }
    fn id(&self) -> Id {
        (self.wire.pane, self.wire.id)
    }
    fn origin(&self, frame: &Frame) -> Option<(i32, i32)> {
        if let Some(instance) = &self.wire.instance {
            let anchor = frame.webviews.iter().find(|w| w.id == *instance)?;
            Some((i32::from(anchor.col), anchor.row))
        } else if let Some(InlineAnchor::Positioned { row, col }) = frame.inline_anchor {
            Some((i32::from(col), row))
        } else {
            None
        }
    }

    pub fn append(&self, frame: &mut Frame, cell: (u32, u32)) {
        let Some((col, row)) = self.origin(frame) else {
            return;
        };
        let image = &self.image;
        let size = self.wire.size;
        let form = self.wire.instance.is_none();
        frame.images.push(ImagePlacement {
            image: image.clone(),
            layer: if form {
                ImageLayer::AboveText
            } else {
                ImageLayer::BelowText
            },
            z: i32::MAX,
            col,
            row,
            offset: [0, 0],
            size: [
                cell.0.saturating_mul(u32::from(size.cols)),
                cell.1.saturating_mul(u32::from(size.rows)),
            ],
            source: [0, 0, image.width, image.height],
        });
    }
}

impl AttachedWindow {
    pub(super) fn show_surfaces(&self) -> bool {
        self.palette.is_none() && !self.history_active() && self.config.error.is_none()
    }
    pub(super) fn surface_targets(
        &self,
        scene: &Scene,
        split: Option<&SplitFrame>,
        scroll: &HashMap<u64, u32>,
    ) -> Vec<Target> {
        scene.surface_targets(
            self.client.local.is_some(),
            split,
            scroll,
            self.renderer.cell_size(),
            self.body_grid(),
            self.renderer.chrome_aperture_top(),
        )
    }
}

impl Scene {
    fn surface_targets(
        &self,
        local_owner: bool,
        split: Option<&SplitFrame>,
        scroll: &HashMap<u64, u32>,
        cell: (u32, u32),
        body: GridPlacement,
        overlay_top: u32,
    ) -> Vec<Target> {
        // Only an authenticated local owner negotiates a LocalSession. Keep
        // the pixels visible to guests without intercepting their PTY input.
        if !local_owner {
            return Vec::new();
        }
        self.surfaces
            .iter()
            .filter(|doc| doc.wire.interactive)
            .filter_map(|doc| {
                let s = &doc.wire;
                let pane = self.pane(s.pane)?;
                let pixels = PanePixels::displayed(split, pane.placement, body, cell);
                let placement = placement(
                    doc.origin(&pane.frame)?,
                    s.size,
                    cell,
                    GridPlacement {
                        origin: pixels.origin,
                        ..body
                    },
                    pixels.clip?,
                    scroll.get(&s.pane).copied().unwrap_or_default(),
                    overlay_top,
                )?;
                Some(Target {
                    id: doc.id(),
                    form: s.instance.is_none(),
                    placement,
                    size: (s.frame.width, s.frame.height),
                    caret: s.frame.caret,
                    focused: s.focused,
                })
            })
            .collect()
    }
}

impl Surfaces {
    // The server already blurred the old document. Drop its local capture
    // before more input can arrive, even if the next present needs a retry.
    pub fn pane_changed(&mut self, active: Option<u64>) {
        if self.focused.is_some_and(|id| Some(id.0) != active) {
            self.set_focus(None);
        }
    }

    fn set_focus(&mut self, focus: Option<Id>) {
        if self.focused != focus {
            if self.hover == self.focused {
                self.hover = None;
            }
            self.focused = focus;
            self.composing = false;
            self.buttons = 0;
        }
    }

    pub fn present(&mut self, targets: Vec<Target>, active: u64, window: &winit::window::Window) {
        // A paint can still carry the old focus after the user has clicked
        // back into the terminal. Only apply a *change* from the server.
        let server_focus = |list: &[Target]| {
            list.iter()
                .rev()
                .find(|t| t.focused && t.id.0 == active)
                .map(|t| t.id)
        };
        let old = server_focus(&self.targets);
        let new = server_focus(&targets);
        let focus = if old != new {
            new
        } else {
            self.focused
                .filter(|id| id.0 == active && targets.iter().any(|t| t.id == *id))
        };
        self.set_focus(focus);
        if let Some(target) = targets.iter().find(|t| Some(t.id) == self.focused)
            && let Some([x, y]) = target.caret
        {
            let bounds = target.placement.bounds;
            window.set_ime_cursor_area(
                PhysicalPosition::new(
                    bounds.left.saturating_add(scale(
                        x,
                        bounds.right - bounds.left,
                        target.size.0 as i32,
                    )),
                    bounds.top.saturating_add(scale(
                        y,
                        bounds.bottom - bounds.top,
                        target.size.1 as i32,
                    )),
                ),
                PhysicalSize::new(1u32, 1u32),
            );
        }
        self.targets = targets;
    }
}

fn scale(value: i32, numerator: i32, denominator: i32) -> i32 {
    let scaled = i64::from(value) * i64::from(numerator) / i64::from(denominator.max(1));
    scaled.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}
