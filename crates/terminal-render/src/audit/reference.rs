//! Native Rune glyphs drawn without the terminal adapter's cell bounds.
use super::{PAD_X, PAD_Y, Renderer, STRIDE, TILE_COLS, TILE_H, TILE_W};
use crate::{
    rune_font::{night_blue_spans_next, private_icon},
    rune_grid::{ProbeGlyph, symbols},
    test_support::read_texture,
};
use bytemuck::Zeroable;
use laztty_display::Frame;
use rune::{
    Color, Cx, El, Env, GridRow, Runtime, Shape, TextStyle, grid,
    render::{Instance, Kind, Renderer as RuneRenderer},
    text::{GlyphEffect, GlyphQuad, RichLayoutOptions, parley::PositionedLayoutItem},
};
use std::rc::Rc;
use windows::core::Result;

#[derive(Default)]
struct Scene {
    rows: Vec<Rc<GridRow>>,
    cols: u16,
    cell: (u32, u32),
}

fn view(scene: &Scene, _: &mut Cx<Scene>) -> El {
    grid(
        scene.cols,
        scene.cell.0 as f32,
        scene.cell.1 as f32,
        scene.rows.clone(),
    )
    .w_full()
    .h_full()
}

pub(super) struct Sample {
    pub(super) contained: bool,
    pub(super) missing: bool,
    pub(super) width: u32,
}

pub(super) struct Reference {
    runtime: Runtime<Scene>,
    pipeline: RuneRenderer,
    scratch: Vec<GlyphQuad>,
}

impl Reference {
    pub(super) fn new(renderer: &Renderer) -> Self {
        let (width, height) = renderer.size;
        let mut runtime = Runtime::new(
            Scene::default(),
            view,
            (width as f32, height as f32),
            Env::new(true, 1.),
        );
        runtime.set_transparent(true);
        renderer.glyphs.configure(&mut runtime);
        let pipeline = RuneRenderer::new(&renderer.surface.device, renderer.surface.format);
        pipeline.attach_text(&mut runtime.text.atlas);
        Self {
            runtime,
            pipeline,
            scratch: Vec::new(),
        }
    }

    pub(super) fn draw(
        &mut self,
        renderer: &Renderer,
        frame: &Frame,
        count: usize,
    ) -> Result<(Vec<[u8; 4]>, Vec<Sample>)> {
        let (cw, ch) = renderer.cell_size();
        let font = &renderer.glyphs;
        // Keep the independent Windfoil reference fresh while the production
        // renderer keeps its cache across every inventory batch.
        self.runtime.text.release_masks();
        let mut rows = (0..frame.rows)
            .map(|_| GridRow::new("", Vec::new(), font.style(false, false)).byte_order(true))
            .collect::<Vec<_>>();
        let mut shapes = (0..frame.rows).map(|_| Shape::new()).collect::<Vec<_>>();
        let mut samples = Vec::with_capacity(count);
        let mut strokes = Vec::new();
        for i in 0..count {
            let col = i % TILE_COLS * TILE_W + PAD_X;
            let row = i / TILE_COLS * TILE_H + PAD_Y;
            let line = &frame.cells[row * STRIDE..(row + 1) * STRIDE];
            let cell = &line[col];
            let icon = private_icon(&cell.text);
            let span =
                1 + u16::from(cell.wide || icon || night_blue_spans_next(cell, line.get(col + 1)));
            let width = cw * u32::from(span);
            let style = if icon {
                font.symbol_style(cell.bold, cell.italic)
            } else {
                font.cell_style(&cell.text, cell.bold, cell.italic, span)
            };
            let stroke = (font.synthetic_bold() && cell.bold).then(|| Stroke {
                text: &cell.text,
                style,
                origin: [(col as u32 * cw) as f32, (row as u32 * ch) as f32],
            });
            let color = Color {
                r: 1.,
                g: 1.,
                b: 1.,
                a: 1.,
            };
            let sprite =
                symbols::add_symbol(&mut shapes[row], &cell.text, col as u16, (cw, ch), color);
            let (contained, missing) = if sprite {
                (true, false)
            } else {
                let layout = self.runtime.text.layout_rich_with(
                    &cell.text,
                    &[],
                    style,
                    1.,
                    None,
                    RichLayoutOptions::default().byte_order(true),
                );
                let missing = layout.lines().any(|line| {
                    line.items().any(|item| match item {
                        PositionedLayoutItem::GlyphRun(run) => {
                            run.glyphs().any(|glyph| glyph.id == 0)
                        }
                        _ => false,
                    })
                });
                self.scratch.clear();
                self.runtime.text.set_glyph_inks(color, &[]);
                self.runtime.text.glyphs_for_layout(
                    &layout,
                    1.,
                    [0., 0.],
                    false,
                    &mut self.scratch,
                );
                if stroke.is_some() {
                    self.runtime
                        .text
                        .set_glyph_effect(Some(GlyphEffect::Stroke {
                            width_px: style.size / 48.,
                        }));
                    self.runtime.text.glyphs_for_layout(
                        &layout,
                        1.,
                        [0., 0.],
                        false,
                        &mut self.scratch,
                    );
                    self.runtime.text.set_glyph_effect(None);
                }
                let contained = self.scratch.iter().all(|glyph| {
                    let [x, y, w, h] = glyph.rect;
                    x >= -(PAD_X as f32) * cw as f32
                        && y >= -(PAD_Y as f32) * ch as f32
                        && x + w <= (TILE_W - PAD_X) as f32 * cw as f32
                        && y + h <= (TILE_H - PAD_Y) as f32 * ch as f32
                });
                if contained {
                    // Retain glyphs with padded atlas edges and use their actual
                    // ink to decide whether the native shape fits its cells.
                    rows[row] =
                        std::mem::replace(&mut rows[row], GridRow::new("", Vec::new(), style))
                            .cell(col as u16, span, cell.text.as_str(), style, color);
                    strokes.extend(stroke);
                }
                (contained, missing)
            };
            samples.push(Sample {
                contained,
                missing,
                width,
            });
        }
        self.runtime.state = Scene {
            rows: rows
                .into_iter()
                .zip(shapes)
                .map(|(row, shape)| Rc::new(row.shape(shape)))
                .collect(),
            cols: frame.cols,
            cell: (cw, ch),
        };
        self.runtime.invalidate();
        self.runtime.frame(0.);
        let stroke_instances = self.render_strokes(&strokes, renderer.size);

        let surface = &renderer.surface;
        let texture = renderer.readback_texture();
        let view = texture.create_view(&Default::default());
        let mut encoder = surface.device.create_command_encoder(&Default::default());
        let runtime = &mut self.runtime;
        for instance in &mut runtime.instances {
            if instance.params[1] == rune::render::KIND_GLYPH {
                instance.params[3] = 1.;
            }
        }
        self.pipeline
            .upload_images(&surface.device, &surface.queue, &mut runtime.images);
        let draw = self.pipeline.prepare_lists(
            &surface.device,
            &surface.queue,
            &mut runtime.text.atlas,
            &[&stroke_instances, &runtime.instances],
            renderer.size,
        );
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.pipeline
                .draw_range(&mut pass, surface.format, draw[0].start..draw[1].end);
        }
        surface.queue.submit([encoder.finish()]);
        Ok((read_texture(renderer, &texture)?, samples))
    }
    fn render_strokes(&mut self, strokes: &[Stroke<'_>], size: (u32, u32)) -> Vec<Instance> {
        let mut instances = Vec::new();
        let clip = [0., 0., size.0 as f32, size.1 as f32];
        let text = &mut self.runtime.text;
        text.set_glyph_inks(Color::WHITE, &[]);
        for stroke in strokes {
            let layout = text.layout_rich_with(
                stroke.text,
                &[],
                stroke.style,
                1.,
                None,
                RichLayoutOptions::default().byte_order(true),
            );
            text.set_glyph_effect(Some(GlyphEffect::Stroke {
                width_px: stroke.style.size / 48.,
            }));
            self.scratch.clear();
            text.glyphs_for_layout(&layout, 1., stroke.origin, false, &mut self.scratch);
            instances.extend(
                self.scratch
                    .iter()
                    .filter(|glyph| glyph.color == 0)
                    .map(|glyph| {
                        let [u, v] = glyph.atlas_uv();
                        Instance {
                            rect: glyph.rect,
                            clip,
                            fill: [1.; 4],
                            params: [0., Kind::Glyph.as_f32(), glyph.atlas_page() as f32, 1.],
                            uv: [u, v, 0., 0.],
                            ..Instance::zeroed()
                        }
                    }),
            );
        }
        text.set_glyph_effect(None);
        instances
    }
}

struct Stroke<'a> {
    text: &'a str,
    style: TextStyle,
    origin: [f32; 2],
}

pub(super) fn unbounded_cpu_masks(
    renderer: &mut Renderer,
    frame: &Frame,
    production: &[[u8; 4]],
    candidates: &[(usize, bool)],
) -> Result<Vec<bool>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let (cw, ch) = renderer.cell_size();
    let (tile_width, tile_height) = (TILE_W as u32 * cw, TILE_H as u32 * ch);
    let font = &renderer.glyphs;
    let probes: Vec<_> = candidates
        .iter()
        .map(|&(i, _)| {
            let col = i % TILE_COLS * TILE_W + PAD_X;
            let row = i / TILE_COLS * TILE_H + PAD_Y;
            let line = &frame.cells[row * STRIDE..(row + 1) * STRIDE];
            let cell = &line[col];
            let icon = private_icon(&cell.text);
            let columns =
                1 + u16::from(cell.wide || icon || night_blue_spans_next(cell, line.get(col + 1)));
            let style = if icon {
                font.symbol_style(cell.bold, cell.italic)
            } else {
                font.cell_style(&cell.text, cell.bold, cell.italic, columns)
            };
            let left = ((col - PAD_X) as u32 * cw) as f32;
            let top = ((row - PAD_Y) as u32 * ch) as f32;
            ProbeGlyph {
                text: &cell.text,
                style,
                stroke: if font.synthetic_bold() && cell.bold {
                    style.size / 48.
                } else {
                    0.
                },
                origin: [(col as u32 * cw) as f32, (row as u32 * ch) as f32],
                guard: [
                    left,
                    top,
                    left + tile_width as f32,
                    top + tile_height as f32,
                ],
            }
        })
        .collect();

    let texture = renderer.readback_texture();
    let view = texture.create_view(&Default::default());
    let mut fallbacks = renderer.body.draw_cpu_masks(&probes, &view, renderer.size);
    if fallbacks.iter().any(|&valid| valid) {
        let reference = read_texture(renderer, &texture)?;
        let width = renderer.size.0 as usize;
        for (valid, probe) in fallbacks.iter_mut().zip(probes) {
            if !*valid {
                continue;
            }
            let [left, top, right, bottom] = probe.guard.map(|edge| edge as usize);
            *valid = (top..bottom).all(|row| {
                let range = row * width + left..row * width + right;
                reference[range.clone()]
                    .iter()
                    .zip(&production[range])
                    .all(|(a, b)| a[3] == b[3])
            });
        }
    }
    Ok(fallbacks)
}
