use super::{BackgroundStyle, GpuSurface, SplitLayers};
use crate::{PositionedBackground, PositionedDivider};
use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 2],
    color: [f32; 4],
}

pub(super) struct SplitBackground {
    pipeline: wgpu::RenderPipeline,
    buffer: Option<wgpu::Buffer>,
}

impl SplitBackground {
    pub(super) fn new(surface: &GpuSurface) -> Self {
        let shader = surface
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("split pane backgrounds"),
                source: wgpu::ShaderSource::Wgsl(SHADER.into()),
            });
        let pipeline = surface
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("split pane backgrounds"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4],
                    })],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(surface.format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
        Self {
            pipeline,
            buffer: None,
        }
    }

    pub(super) fn draw(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        surface: &GpuSurface,
        style: BackgroundStyle,
        split: SplitLayers<'_>,
    ) {
        let (width, height) = style.placement.viewport;
        let x_pos = |x: u32| 2. * x as f32 / width as f32 - 1.;
        let y_pos = |y: u32| 1. - 2. * y as f32 / height as f32;
        let mut vertices = Vec::with_capacity(6 * (split.backgrounds.len() + split.dividers.len()));
        let mut append = |[left, top, w, h]: [u32; 4], color| {
            let (left, right) = (x_pos(left), x_pos(left + w));
            let (top, bottom) = (y_pos(top), y_pos(top + h));
            vertices.extend(
                [
                    [left, top],
                    [right, top],
                    [left, bottom],
                    [left, bottom],
                    [right, top],
                    [right, bottom],
                ]
                .map(|position| Vertex { position, color }),
            );
        };
        for pane in split.backgrounds {
            append(pane.clip, premultiplied(pane, style.opacity));
        }
        for divider in split.dividers {
            if let Some(clip) = divider_stroke(divider, style.cell_size) {
                let c = divider.color;
                append(
                    clip,
                    [
                        f32::from(c.r) / 255.,
                        f32::from(c.g) / 255.,
                        f32::from(c.b) / 255.,
                        1.,
                    ],
                );
            }
        }
        let data = bytemuck::cast_slice(&vertices);
        let size = data.len() as u64;
        if self
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size() < size)
        {
            self.buffer = Some(surface.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("split pane background vertices"),
                size: size.next_power_of_two(),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.buffer.as_ref().unwrap();
        surface.queue.write_buffer(buffer, 0, data);
        pass.set_scissor_rect(0, 0, width, height);
        pass.set_pipeline(&self.pipeline);
        pass.set_vertex_buffer(0, buffer.slice(..size));
        pass.draw(0..vertices.len() as u32, 0..1);
    }
}

fn divider_stroke(divider: &PositionedDivider, (cw, ch): (u32, u32)) -> Option<[u32; 4]> {
    // Straight box-drawing sprites have a solid stroke with the same span on every scan line.
    let (glyph, axis, count, stride) = if divider.vertical {
        ('│', 0, cw, 1)
    } else {
        ('─', 1, ch, cw)
    };
    let sprite = sugarloaf::sprite::rasterize(glyph as u32, cw, ch)?;
    let indices = 0..count;
    let stroke = |i: &u32| sprite.bytes[(*i * stride) as usize] != 0;
    let first = indices.clone().find(stroke)?;
    let last = indices.rev().find(stroke)?;
    let origin = i64::from([divider.origin.0, divider.origin.1][axis]);
    let mut clip = divider.clip;
    let start = i64::from(clip[axis]).max(origin + i64::from(first));
    let end = i64::from(clip[axis] + clip[axis + 2]).min(origin + i64::from(last) + 1);
    if end <= start {
        return None;
    }
    clip[axis] = start as u32;
    clip[axis + 2] = (end - start) as u32;
    Some(clip)
}

fn premultiplied(pane: &PositionedBackground, opacity: f32) -> [f32; 4] {
    let c = pane.color;
    let mut rgb = [c.r, c.g, c.b].map(|v| f32::from(v) / 255.);
    if !pane.active {
        // Match Sugarloaf's grid shader so the background stays continuous when the pane settles.
        let linear = rgb.map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        let value = linear[0].max(linear[1]).max(linear[2]);
        rgb = linear.map(|v| {
            let dimmed = 0.8 * (0.1 * value + 0.9 * v);
            if dimmed <= 0.0031308 {
                12.92 * dimmed
            } else {
                1.055 * dimmed.powf(1. / 2.4) - 0.055
            }
        });
    }
    [
        rgb[0] * opacity,
        rgb[1] * opacity,
        rgb[2] * opacity,
        opacity,
    ]
}

const SHADER: &str = r#"
struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vertex(@location(0) position: vec2<f32>, @location(1) color: vec4<f32>) -> Output {
    return Output(vec4(position, 0., 1.), color);
}

@fragment
fn fragment(input: Output) -> @location(0) vec4<f32> {
    return input.color;
}
"#;
