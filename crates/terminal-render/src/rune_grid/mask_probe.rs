//! Independent placement of native CPU fallback masks for the glyph audit.
use super::{RuneGrid, tiles::mask};
use rune::{
    Color, TextStyle,
    text::{ATLAS_SIZE, GlyphEffect, GlyphQuad, RichLayoutOptions, TextSystem, outline::Emit},
};

pub(crate) struct ProbeGlyph<'a> {
    pub(crate) text: &'a str,
    pub(crate) style: TextStyle,
    pub(crate) stroke: f32,
    pub(crate) origin: [f32; 2],
    pub(crate) guard: [f32; 4],
}

impl RuneGrid {
    pub(crate) fn draw_cpu_masks(
        &mut self,
        glyphs: &[ProbeGlyph<'_>],
        view: &wgpu::TextureView,
        viewport: (u32, u32),
    ) -> Vec<bool> {
        let text = &mut self.runtime.text;
        text.set_emit(Emit::Atlas);
        text.set_glyph_inks(Color::WHITE, &[]);
        let exponent = text.coverage_exponent([1.; 4]);
        let mut instances = Vec::new();
        let mut quads = Vec::new();
        let mut valid = Vec::with_capacity(glyphs.len());
        for glyph in glyphs {
            let layout = text.layout_rich_with(
                glyph.text,
                &[],
                glyph.style,
                1.,
                None,
                RichLayoutOptions::default().byte_order(true),
            );
            quads.clear();
            text.glyphs_for_layout(&layout, 1., glyph.origin, false, &mut quads);
            // Rune leaves GPU-filled masks zero in its CPU copy. Read a
            // different reference only when the resolved mask is CPU-backed.
            let cpu = !quads.is_empty() && quads.iter().all(|q| cpu_mask(text, q));
            let contained = |q: &GlyphQuad| {
                let [x, y, w, h] = q.rect;
                x >= glyph.guard[0]
                    && y >= glyph.guard[1]
                    && x + w <= glyph.guard[2]
                    && y + h <= glyph.guard[3]
            };
            if !cpu {
                valid.push(false);
                continue;
            }
            let fills = quads.len();
            if glyph.stroke > 0. {
                text.set_glyph_effect(Some(GlyphEffect::Stroke {
                    width_px: glyph.stroke,
                }));
                text.glyphs_for_layout(&layout, 1., glyph.origin, false, &mut quads);
                text.set_glyph_effect(None);
            }
            let fits = quads.iter().all(contained);
            valid.push(fits);
            if !fits {
                continue;
            }
            // Use the full audit tile as a guard. The terminal's logical cell
            // clip, offsets and size adjustment are deliberately absent.
            instances.extend(
                quads[fills..]
                    .iter()
                    .chain(&quads[..fills])
                    .filter(|q| q.color == 0)
                    .map(|quad| mask(quad, glyph.guard, [1.; 4], exponent)),
            );
        }
        if !valid.iter().any(|&v| v) {
            return valid;
        }
        let range = self.pipeline.prepare_lists(
            &self.device,
            &self.queue,
            &mut text.atlas,
            &[&instances],
            viewport,
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.pipeline
                .draw_range(&mut pass, self.format, range[0].clone());
        }
        self.queue.submit([encoder.finish()]);
        valid
    }
}

fn cpu_mask(text: &TextSystem, glyph: &GlyphQuad) -> bool {
    if glyph.color != 0 || glyph.outline.is_some() {
        return false;
    }
    let [u, v] = glyph.atlas_uv().map(|v| v as usize);
    let [_, _, width, height] = glyph.rect.map(|v| v as usize);
    let channels = if glyph.lcd { 3 } else { 1 };
    text.atlas
        .page_data(glyph.atlas_page())
        .is_some_and(|data| {
            (v..v + height).any(|y| {
                let start = y * ATLAS_SIZE as usize + u;
                data.get(start..start + channels * width)
                    .is_some_and(|row| row.iter().any(|&value| value != 0))
            })
        })
}
