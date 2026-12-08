use bytemuck::Zeroable;
use laztty_core::Rgb;
use sugarloaf::grid::{CellBg, GridUniforms, webgpu::WgpuGridRenderer};

mod split;

use crate::{GridPlacement, PaneFocus, SplitLayers, gpu_surface::GpuSurface};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct BackgroundStyle {
    pub color: Rgb,
    pub opacity: f32,
    pub placement: GridPlacement,
    pub grid_size: (u16, u16),
    pub cell_size: (u32, u32),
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

#[derive(Default)]
pub(crate) struct WindowBackground {
    last: Option<(BackgroundStyle, Option<PaneFocus>)>,
    prepared: Option<(BackgroundStyle, PaneFocus)>,
    grid: Option<WgpuGridRenderer>,
    split: Option<split::SplitBackground>,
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
        let Some(pane) = focus else { return };
        let (cols, rows) = style.grid_size;
        let (cw, ch) = style.cell_size;
        let Some([x, y, width, height]) = style.placement.clip_grid((cols, rows), (cw, ch)) else {
            return;
        };
        let grid = self.grid.get_or_insert_with(|| {
            WgpuGridRenderer::new_from_device(&surface.device, &surface.queue, surface.format, 1, 1)
        });
        if self
            .prepared
            .as_ref()
            .is_none_or(|(previous, focus)| *previous != style || focus != pane)
        {
            grid.resize(cols.into(), rows.into());
            // Sugarloaf encodes the divider in alpha 1 and regular default cells
            // in alpha 0. It replaces both with the configured window opacity and
            // applies the existing inactive-pane dimming only to regular cells.
            let mut row_colors = vec![CellBg::TRANSPARENT; usize::from(cols)];
            let cell_color = |rgb: Rgb, divider| CellBg {
                rgba: [rgb.r, rgb.g, rgb.b, divider],
            };
            for row in 0..rows {
                row_colors.fill(cell_color(style.color, 1));
                for background in &pane.backgrounds {
                    let [left, top, width, height] = background.rect;
                    let right = left.saturating_add(width).min(cols);
                    if top <= row && row < top.saturating_add(height) && left < right {
                        row_colors[usize::from(left)..usize::from(right)]
                            .fill(cell_color(background.color, 0));
                    }
                }
                grid.write_row(row.into(), &row_colors, &[]);
            }
            self.prepared = Some((style, pane.clone()));
        }

        pass.set_scissor_rect(x, y, width, height);
        grid.render_bg(
            pass,
            &GridUniforms {
                grid_padding: [y as f32, 0., 0., x as f32],
                grid_size: [cols.into(), rows.into()],
                cell_size: [cw as f32, ch as f32],
                flags: GridUniforms::FLAG_PANE_EFFECT,
                pane_rect: pane.active.map(u32::from),
                pane_opacity: [style.opacity, 0., 0., 0.],
                ..GridUniforms::zeroed()
            },
        );
        if !split.backgrounds.is_empty() {
            self.split
                .get_or_insert_with(|| split::SplitBackground::new(surface))
                .draw(pass, surface, style, split);
        }
    }

    pub fn remember(&mut self, style: BackgroundStyle, focus: Option<&PaneFocus>, split: bool) {
        self.last = Some((style, focus.cloned()));
        self.was_split = split;
    }
}
