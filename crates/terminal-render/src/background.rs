use laztty_core::Rgb;

mod rects;

use crate::{
    GridPlacement, PaneFocus, SplitLayers, gpu_surface::GpuSurface, pane_cards::CardStyle,
};
use rects::BackgroundRects;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct BackgroundStyle {
    pub color: Rgb,
    pub opacity: f32,
    pub placement: GridPlacement,
    pub grid_size: (u16, u16),
    pub cell_size: (u32, u32),
    pub chrome_overlay: u32,
    pub cards: Option<CardStyle>,
}

impl BackgroundStyle {
    pub fn clear_color(self) -> wgpu::Color {
        let a = f64::from(self.opacity);
        let channel = |value: u8| f64::from(value) / 255. * a;
        wgpu::Color {
            r: channel(self.color.r),
            g: channel(self.color.g),
            b: channel(self.color.b),
            a,
        }
    }
}

/// The inactive-pane effect reduces saturation and value in linear RGB.
pub(crate) fn pane_rgb(color: Rgb, active: bool) -> [f32; 3] {
    let rgb = [color.r, color.g, color.b].map(|v| f32::from(v) / 255.);
    if active {
        return rgb;
    }
    let linear = rgb.map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let value = linear[0].max(linear[1]).max(linear[2]);
    linear.map(|v| {
        let dimmed = 0.8 * (0.1 * value + 0.9 * v);
        if dimmed <= 0.0031308 {
            12.92 * dimmed
        } else {
            1.055 * dimmed.powf(1. / 2.4) - 0.055
        }
    })
}

#[derive(Default)]
pub(crate) struct WindowBackground {
    last: Option<(BackgroundStyle, Option<PaneFocus>)>,
    prepared: Option<(BackgroundStyle, PaneFocus)>,
    rects: Option<BackgroundRects>,
    was_split: bool,
}

impl WindowBackground {
    pub fn needs_paint(
        &self,
        style: BackgroundStyle,
        focus: Option<&PaneFocus>,
        split: bool,
    ) -> bool {
        split
            || self.was_split
            || self
                .last
                .as_ref()
                .is_none_or(|(previous, pane)| *previous != style || pane.as_ref() != focus)
    }

    pub fn draw(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        surface: &GpuSurface,
        style: BackgroundStyle,
        focus: Option<&PaneFocus>,
        split: SplitLayers<'_>,
    ) {
        let splitting = !split.backgrounds.is_empty() || !split.dividers.is_empty();
        if !splitting && focus.is_none_or(|pane| pane.backgrounds.is_empty()) {
            return;
        }
        let rects = self
            .rects
            .get_or_insert_with(|| BackgroundRects::new(surface));
        if splitting
            || self
                .prepared
                .as_ref()
                .is_none_or(|(previous, pane)| *previous != style || Some(pane) != focus)
        {
            rects.prepare(surface, style, focus, split);
            self.prepared = if splitting {
                None
            } else {
                focus.cloned().map(|pane| (style, pane))
            };
        }
        rects.draw(pass, style.placement.viewport, style.chrome_overlay);
    }

    pub fn draw_dividers(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        surface: &GpuSurface,
        style: BackgroundStyle,
        split: SplitLayers<'_>,
    ) {
        if split.dividers.is_empty() {
            return;
        }
        let rects = self
            .rects
            .get_or_insert_with(|| BackgroundRects::new(surface));
        rects.prepare_dividers(surface, style, split.dividers);
        self.prepared = None;
        rects.draw(pass, style.placement.viewport, style.chrome_overlay);
    }

    pub fn remember(&mut self, style: BackgroundStyle, focus: Option<&PaneFocus>, split: bool) {
        self.last = Some((style, focus.cloned()));
        self.was_split = split;
    }
}
