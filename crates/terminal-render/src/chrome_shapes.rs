//! Antialiased vector primitives under the chrome text: the sidebar's pills and
//! icon outlines. One pipeline per renderer and one small instance buffer per
//! chrome layer, rewritten only when the shapes or their placement change.
use crate::gpu_surface::GpuSurface;
use bytemuck::{Pod, Zeroable};
use laztty_display::Rgb;

/// A primitive in pixels relative to its chrome layer's origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChromeShape {
    /// A rounded box: x, y, width, height. A zero stroke fills it; otherwise
    /// a stroke of that width runs just inside the edge.
    Box {
        rect: [f32; 4],
        radius: f32,
        stroke: f32,
        color: Rgb,
        alpha: f32,
    },
    /// A round-capped line between two points.
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        color: Rgb,
        alpha: f32,
    },
    /// An axis-aligned rectangle that replaces target pixels with the render
    /// pass's clear/backdrop premultiplied RGBA (no blending).
    Backdrop { rect: [f32; 4] },
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    quad: [f32; 4],
    geometry: [f32; 4],
    fill: [f32; 4],
    params: [f32; 4],
}

const _: () = assert!(
    size_of::<Instance>() == 64,
    "GPU instance buffer stride must match Instance layout"
);

fn premultiplied(color: Rgb, alpha: f32) -> [f32; 4] {
    let a = alpha.clamp(0., 1.);
    let [r, g, b] = [color.r, color.g, color.b].map(|v| f32::from(v) / 255. * a);
    [r, g, b, a]
}

impl Instance {
    fn new(
        shape: ChromeShape,
        origin: (i32, i32),
        viewport: (u32, u32),
        backdrop: [f32; 4],
    ) -> Self {
        let (dx, dy) = (origin.0 as f32, origin.1 as f32);
        // The box or the segment's end points, the fill and the shader params,
        // and how far the shape reaches past the geometry's bounding box.
        let (geometry, fill, params, pad) = match shape {
            ChromeShape::Box {
                rect: [x, y, w, h],
                radius,
                stroke,
                color,
                alpha,
            } => (
                [x + dx, y + dy, x + w + dx, y + h + dy],
                premultiplied(color, alpha),
                [0., radius.min(0.5 * w.min(h)).max(0.), stroke.max(0.), 0.],
                1.,
            ),
            ChromeShape::Line {
                from,
                to,
                width,
                color,
                alpha,
            } => (
                [from[0] + dx, from[1] + dy, to[0] + dx, to[1] + dy],
                premultiplied(color, alpha),
                [1., 0., width.max(0.), 0.],
                0.5 * width.max(0.) + 1.,
            ),
            ChromeShape::Backdrop { rect: [x, y, w, h] } => (
                [x + dx, y + dy, x + w + dx, y + h + dy],
                backdrop,
                [0.; 4],
                0.,
            ),
        };
        let bounds = [
            geometry[0].min(geometry[2]) - pad,
            geometry[1].min(geometry[3]) - pad,
            geometry[0].max(geometry[2]) + pad,
            geometry[1].max(geometry[3]) + pad,
        ];
        let (w, h) = (viewport.0.max(1) as f32, viewport.1.max(1) as f32);
        Self {
            quad: [
                2. * bounds[0] / w - 1.,
                1. - 2. * bounds[1] / h,
                2. * bounds[2] / w - 1.,
                1. - 2. * bounds[3] / h,
            ],
            geometry,
            fill,
            params,
        }
    }
}

pub(crate) struct ShapePipeline {
    pipeline: rune_gpu::RenderPipeline,
    backdrop: rune_gpu::RenderPipeline,
}

impl ShapePipeline {
    pub fn new(surface: &GpuSurface) -> Self {
        let device = &surface.device;
        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("chrome shapes"),
            source: rune_gpu::ShaderSource::Wgsl(include_str!("chrome_shapes.wgsl").into()),
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("chrome shapes"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let make = |label, entry_point, blend| {
            device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: rune_gpu::VertexState {
                    module: &shader,
                    entry_point: Some("quad"),
                    compilation_options: Default::default(),
                    buffers: &[Some(rune_gpu::VertexBufferLayout {
                        array_stride: size_of::<Instance>() as u64,
                        step_mode: rune_gpu::VertexStepMode::Instance,
                        attributes: &rune_gpu::vertex_attr_array![
                            0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4
                        ],
                    })],
                },
                primitive: rune_gpu::PrimitiveState {
                    topology: rune_gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format: surface.format,
                        blend: Some(blend),
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            pipeline: make(
                "chrome shapes",
                "shape",
                rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            ),
            backdrop: make("chrome backdrop", "solid", rune_gpu::BlendState::REPLACE),
        }
    }
}

/// A layer's uploaded shapes.
#[derive(Default)]
pub(crate) struct ShapeBuffer {
    buffer: crate::gpu_buffer::UploadBuffer,
    backdrop_count: u32,
    shape_count: u32,
    scratch: Vec<Instance>,
}

impl ShapeBuffer {
    pub fn upload(
        &mut self,
        surface: &GpuSurface,
        shapes: &[ChromeShape],
        origin: (i32, i32),
        viewport: (u32, u32),
        backdrop: [f32; 4],
    ) {
        self.scratch.clear();
        self.scratch.extend(
            shapes
                .iter()
                .filter(|shape| matches!(shape, ChromeShape::Backdrop { .. }))
                .map(|&shape| Instance::new(shape, origin, viewport, backdrop)),
        );
        self.backdrop_count = self.scratch.len() as u32;
        self.scratch.extend(
            shapes
                .iter()
                .filter(|shape| !matches!(shape, ChromeShape::Backdrop { .. }))
                .map(|&shape| Instance::new(shape, origin, viewport, backdrop)),
        );
        self.shape_count = self.scratch.len() as u32 - self.backdrop_count;
        let bytes: &[u8] = bytemuck::cast_slice(&self.scratch);
        self.buffer.upload(
            &surface.device,
            &surface.queue,
            "chrome shape instances",
            bytes,
        );
    }

    /// Draw within a scissor of x, y, width, height, already fitted to the target.
    pub fn draw(
        &self,
        pipeline: &ShapePipeline,
        pass: &mut rune_gpu::RenderPass<'_>,
        clip: [u32; 4],
    ) {
        let Some(buffer) = self
            .buffer
            .buffer()
            .filter(|_| self.backdrop_count > 0 || self.shape_count > 0)
        else {
            return;
        };
        let [x, y, w, h] = clip;
        if w == 0 || h == 0 {
            return;
        }
        pass.set_scissor_rect(x, y, w, h);
        pass.set_vertex_buffer(0, buffer.slice(..));
        if self.backdrop_count > 0 {
            pass.set_pipeline(&pipeline.backdrop);
            pass.draw(0..4, 0..self.backdrop_count);
        }
        if self.shape_count > 0 {
            pass.set_pipeline(&pipeline.pipeline);
            pass.draw(
                0..4,
                self.backdrop_count..self.backdrop_count + self.shape_count,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_cover_the_shape_with_an_antialiasing_margin_in_client_pixels() {
        let white = Rgb {
            r: 255,
            g: 255,
            b: 255,
        };
        let pill = Instance::new(
            ChromeShape::Box {
                rect: [10., 20., 100., 28.],
                radius: 99.,
                stroke: 0.,
                color: white,
                alpha: 0.5,
            },
            (4, -6),
            (200, 100),
            [0.; 4],
        );
        assert_eq!(pill.geometry, [14., 14., 114., 42.]);
        assert_eq!(pill.params[1], 14., "the radius stops at half the height");
        assert_eq!(pill.fill, [0.5; 4], "premultiplied");
        assert_eq!(
            pill.quad,
            [
                2. * 13. / 200. - 1.,
                1. - 2. * 13. / 100.,
                2. * 115. / 200. - 1.,
                1. - 2. * 43. / 100.
            ]
        );

        let line = Instance::new(
            ChromeShape::Line {
                from: [8., 4.],
                to: [2., 10.],
                width: 2.,
                color: white,
                alpha: 1.,
            },
            (0, 0),
            (100, 100),
            [0.; 4],
        );
        assert_eq!(
            line.geometry,
            [8., 4., 2., 10.],
            "endpoints keep their order"
        );
        assert_eq!(line.quad[0], 2. * 0. / 100. - 1., "covers the cap");

        let backdrop = [0.04, 0.05, 0.06, 0.5];
        let band = Instance::new(
            ChromeShape::Backdrop {
                rect: [0., 0., 100., 26.],
            },
            (20, 0),
            (200, 100),
            backdrop,
        );
        assert_eq!(band.geometry, [20., 0., 120., 26.]);
        assert_eq!(band.fill, backdrop, "exact pass backdrop RGBA");
        assert_eq!(
            band.quad,
            [
                2. * 20. / 200. - 1.,
                1.,
                2. * 120. / 200. - 1.,
                1. - 2. * 26. / 100.,
            ],
            "exact bounds without antialiasing margin"
        );
    }
}
