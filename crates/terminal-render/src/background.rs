use laztty_display::Rgb;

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
    pub fn clear_color(self) -> rune_gpu::Color {
        let a = f64::from(self.opacity);
        let channel = |value: u8| f64::from(value) / 255. * a;
        rune_gpu::Color {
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
        pass: &mut rune_gpu::RenderPass<'_>,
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
        pass: &mut rune_gpu::RenderPass<'_>,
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

    fn legacy_srgb_to_linear(v: f32) -> f32 {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn legacy_linear_to_srgb(v: f32) -> f32 {
        if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    }

    #[test]
    fn pane_color_helpers_match_legacy_srgb_snapshot_and_all_8bit_channels() {
        let snapshots: &[(Rgb, [f32; 3], [f32; 3])] = &[
            (Rgb { r: 0, g: 0, b: 0 }, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
            (
                Rgb { r: 5, g: 10, b: 15 },
                [0.0014749, 0.0025676, 0.0038216],
                [0.0190551, 0.0331728, 0.0487177],
            ),
            (
                Rgb {
                    r: 180,
                    g: 60,
                    b: 30,
                },
                [0.3651288, 0.0690469, 0.0458607],
                [0.6383274, 0.2913879, 0.2370917],
            ),
            (
                Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                },
                [0.8, 0.8, 0.8],
                [0.9063318, 0.9063318, 0.9063318],
            ),
        ];

        for &(rgb, expected_inactive_linear, expected_inactive_srgb) in snapshots {
            let active_srgb = pane_rgb(rgb, true);
            assert_eq!(
                active_srgb,
                [rgb.r, rgb.g, rgb.b].map(|v| f32::from(v) / 255.)
            );

            let legacy_linear = active_srgb.map(legacy_srgb_to_linear);
            let value = legacy_linear[0].max(legacy_linear[1]).max(legacy_linear[2]);
            let legacy_inactive_linear = legacy_linear.map(|v| 0.8 * (0.1 * value + 0.9 * v));
            let legacy_inactive_srgb = legacy_inactive_linear.map(legacy_linear_to_srgb);

            let actual_inactive_linear = pane_linear_rgb(rgb, false);
            let actual_inactive_srgb = pane_rgb(rgb, false);
            for i in 0..3 {
                assert!(
                    (actual_inactive_linear[i] - legacy_inactive_linear[i]).abs() < 1e-6,
                    "linear mismatch for {rgb:?}[{i}]: actual={} legacy={}",
                    actual_inactive_linear[i],
                    legacy_inactive_linear[i]
                );
                assert!(
                    (actual_inactive_linear[i] - expected_inactive_linear[i]).abs() < 1e-6,
                    "linear snapshot mismatch for {rgb:?}[{i}]: actual={} expected={}",
                    actual_inactive_linear[i],
                    expected_inactive_linear[i]
                );
                assert!(
                    (actual_inactive_srgb[i] - legacy_inactive_srgb[i]).abs() < 1e-6,
                    "srgb mismatch for {rgb:?}[{i}]: actual={} legacy={}",
                    actual_inactive_srgb[i],
                    legacy_inactive_srgb[i]
                );
                assert!(
                    (actual_inactive_srgb[i] - expected_inactive_srgb[i]).abs() < 1e-6,
                    "srgb snapshot mismatch for {rgb:?}[{i}]: actual={} expected={}",
                    actual_inactive_srgb[i],
                    expected_inactive_srgb[i]
                );
            }
        }

        // Verify exact equivalence against the legacy transfer curve for all 256 8-bit levels.
        for channel in 0..=255u8 {
            let srgb = f32::from(channel) / 255.;
            let legacy_lin = legacy_srgb_to_linear(srgb);
            let actual_lin = pane_linear_rgb(
                Rgb {
                    r: channel,
                    g: channel,
                    b: channel,
                },
                true,
            )[0];
            assert!(
                (actual_lin - legacy_lin).abs() < 1e-6,
                "decode mismatch at {channel}: actual={actual_lin} legacy={legacy_lin}"
            );
            let legacy_enc = legacy_linear_to_srgb(0.8 * legacy_lin);
            let actual_enc = pane_rgb(
                Rgb {
                    r: channel,
                    g: channel,
                    b: channel,
                },
                false,
            )[0];
            assert!(
                (actual_enc - legacy_enc).abs() < 1e-6,
                "encode mismatch at {channel}: actual={actual_enc} legacy={legacy_enc}"
            );
        }
    }
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use crate::test_support::HiddenWindow;
    use windows::core::{Result, w};

    #[test]
    fn pane_background_pipeline_initializes_on_dx12() -> Result<()> {
        let window = HiddenWindow::new(w!("pane background pipeline"))?;
        let surface = GpuSurface::new(window.0, 80, 60)?;
        let _rects = BackgroundRects::new(&surface);
        surface.check_device()
    }
}
