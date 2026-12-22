use super::{BackgroundStyle, GpuSurface, PaneFocus, SplitLayers, pane_rgb};
use crate::{PositionedDivider, gpu_buffer::UploadBuffer, rune_grid::symbols::divider_span};
use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 2],
    color: [f32; 4],
}

const _: () = assert!(
    size_of::<Vertex>() == 24,
    "GPU vertex buffer stride must match Vertex layout"
);

pub(super) struct BackgroundRects {
    pipeline: rune_gpu::RenderPipeline,
    buffer: UploadBuffer,
    vertices: Vec<Vertex>,
}

impl BackgroundRects {
    pub(super) fn new(surface: &GpuSurface) -> Self {
        let shader = surface
            .device
            .create_shader_module(rune_gpu::ShaderModuleDescriptor {
                label: Some("pane backgrounds"),
                source: rune_gpu::ShaderSource::Wgsl(SHADER.into()),
            });
        let layout = surface
            .device
            .create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("pane backgrounds"),
                bind_group_layouts: &[],
                immediate_size: 0,
            });
        let pipeline = surface
            .device
            .create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                label: Some("pane backgrounds"),
                layout: Some(&layout),
                vertex: rune_gpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[Some(rune_gpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: rune_gpu::VertexStepMode::Vertex,
                        attributes: &rune_gpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4],
                    })],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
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
            buffer: UploadBuffer::default(),
            vertices: Vec::new(),
        }
    }

    pub(super) fn prepare(
        &mut self,
        surface: &GpuSurface,
        style: BackgroundStyle,
        focus: Option<&PaneFocus>,
        split: SplitLayers<'_>,
    ) {
        self.vertices.clear();
        let (width, height) = style.placement.viewport;
        let x_pos = |x: u32| 2. * x as f32 / width as f32 - 1.;
        let y_pos = |y: u32| 1. - 2. * y as f32 / height as f32;
        let mut append = |[left, top, w, h]: [u32; 4], color| {
            let (left, right) = (x_pos(left), x_pos(left + w));
            let (top, bottom) = (y_pos(top), y_pos(top + h));
            self.vertices.extend(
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
        let premultiplied = |color, opacity, active| {
            let [r, g, b] = pane_rgb(color, active).map(|v| v * opacity);
            [r, g, b, opacity]
        };
        if let Some(focus) = focus {
            for pane in &focus.backgrounds {
                let [x, y, cols, rows] = pane.rect;
                let cols = cols.min(style.grid_size.0.saturating_sub(x));
                let rows = rows.min(style.grid_size.1.saturating_sub(y));
                let placement = style.placement.at_cell((x, y), style.cell_size);
                if let Some(clip) = placement.clip_grid((cols, rows), style.cell_size) {
                    append(
                        clip.as_array(),
                        premultiplied(pane.color, style.opacity, pane.rect == focus.active),
                    );
                }
            }
        }
        for pane in split.backgrounds {
            append(
                pane.clip,
                premultiplied(pane.color, style.opacity, pane.active),
            );
        }
        for divider in split.dividers {
            if let Some(clip) = divider_stroke(divider, style.cell_size) {
                append(clip, premultiplied(divider.color, 1., true));
            }
        }

        let data = bytemuck::cast_slice(&self.vertices);
        self.buffer.upload(
            &surface.device,
            &surface.queue,
            "pane background vertices",
            data,
        );
    }

    pub(super) fn prepare_dividers(
        &mut self,
        surface: &GpuSurface,
        style: BackgroundStyle,
        dividers: &[PositionedDivider],
    ) {
        self.vertices.clear();
        let (width, height) = style.placement.viewport;
        let x_pos = |x: u32| 2. * x as f32 / width as f32 - 1.;
        let y_pos = |y: u32| 1. - 2. * y as f32 / height as f32;
        for divider in dividers {
            let Some([left, top, w, h]) = divider_stroke(divider, style.cell_size) else {
                continue;
            };
            let (left, right) = (x_pos(left), x_pos(left + w));
            let (top, bottom) = (y_pos(top), y_pos(top + h));
            let [r, g, b] = pane_rgb(divider.color, true);
            let color = [r, g, b, 1.];
            self.vertices.extend(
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
        }
        let data = bytemuck::cast_slice(&self.vertices);
        self.buffer.upload(
            &surface.device,
            &surface.queue,
            "pane divider vertices",
            data,
        );
    }

    pub(super) fn draw(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        (width, height): (u32, u32),
        top: u32,
    ) {
        let size = size_of_val(self.vertices.as_slice()) as u64;
        let top = top.min(height);
        let clip_height = height - top;
        if let Some(buffer) = self
            .buffer
            .buffer()
            .filter(|_| size != 0 && width != 0 && clip_height != 0)
        {
            pass.set_scissor_rect(0, top, width, clip_height);
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, buffer.slice(..size));
            pass.draw(0..self.vertices.len() as u32, 0..1);
        }
    }
}

fn divider_stroke(divider: &PositionedDivider, cell_size: (u32, u32)) -> Option<[u32; 4]> {
    let (offset, thickness) = divider_span(divider.vertical, cell_size)?;
    let axis = usize::from(!divider.vertical);
    let origin = i64::from([divider.origin.0, divider.origin.1][axis]);
    let mut clip = divider.clip;
    let band_end = i64::from(clip[axis]) + i64::from(clip[axis + 2]);
    let stroke_start = origin + i64::from(offset);
    let start = i64::from(clip[axis]).max(stroke_start);
    let end = band_end.min(stroke_start + i64::from(thickness));
    if end <= start {
        return None;
    }
    clip[axis] = u32::try_from(start).ok()?;
    clip[axis + 2] = u32::try_from(end - start).ok()?;
    Some(clip)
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
