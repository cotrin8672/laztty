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
pub(crate) fn pane_linear_rgb(color: Rgb, active: bool) -> [f32; 3] {
    let linear = [color.r, color.g, color.b].map(|v| rune::color::srgb_decode(f32::from(v) / 255.));
    if active {
        return linear;
    }
    let value = linear[0].max(linear[1]).max(linear[2]);
    linear.map(|v| 0.8 * (0.1 * value + 0.9 * v))
}

/// The inactive-pane effect as sRGB channels in `0.0..=1.0`.
pub(crate) fn pane_rgb(color: Rgb, active: bool) -> [f32; 3] {
    if active {
        return [color.r, color.g, color.b].map(|v| f32::from(v) / 255.);
    }
    pane_linear_rgb(color, false).map(rune::color::srgb_encode)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_color_helpers_dim_in_linear_srgb_and_roundtrip() {
        let samples = [
            Rgb { r: 0, g: 0, b: 0 },
            Rgb { r: 5, g: 10, b: 15 },
            Rgb {
                r: 180,
                g: 60,
                b: 30,
            },
            Rgb {
                r: 255,
                g: 255,
                b: 255,
            },
        ];
        for rgb in samples {
            let active_srgb = pane_rgb(rgb, true);
            assert_eq!(
                active_srgb,
                [rgb.r, rgb.g, rgb.b].map(|v| f32::from(v) / 255.)
            );
            let active_linear = pane_linear_rgb(rgb, true);
            for (a, b) in active_linear
                .into_iter()
                .zip(active_srgb.map(rune::color::srgb_decode))
            {
                assert!((a - b).abs() < 1e-6);
            }

            let inactive_linear = pane_linear_rgb(rgb, false);
            let inactive_srgb = pane_rgb(rgb, false);
            for (a, b) in inactive_srgb
                .into_iter()
                .zip(inactive_linear.map(rune::color::srgb_encode))
            {
                assert!((a - b).abs() < 1e-6);
            }
        }
    }
}
