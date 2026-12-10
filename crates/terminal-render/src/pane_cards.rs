use crate::{PaneFocus, SplitLayers, background::BackgroundStyle, gpu_surface::GpuSurface};
use bytemuck::{Pod, Zeroable};

mod geometry;

use geometry::append_cards;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct CardStyle {
    pub dpi: u32,
    pub glow: Option<laztty_core::Rgb>,
    pub inset: u32,
    pub bottom: u32,
    pub chrome_overlay: u32,
}

impl CardStyle {
    pub fn pixels(dips: u32, dpi: u32) -> u32 {
        ((u64::from(dips) * u64::from(dpi) + 48) / 96) as u32
    }

    pub fn margin(dpi: u32) -> u32 {
        Self::pixels(6, dpi)
    }

    pub fn top_gutter(self) -> u32 {
        self.inset.saturating_sub(Self::margin(self.dpi))
    }

    pub fn aperture_top(self) -> u32 {
        if self.chrome_overlay > 0 {
            self.chrome_overlay.saturating_add(self.top_gutter())
        } else {
            0
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Card {
    quad: [f32; 4],
    bounds: [f32; 4],
    content: [f32; 4],
    fill: [f32; 4],
    base: [f32; 4],
    radius: f32,
    glow: [f32; 4],
    opacity: f32,
}

pub(crate) struct PaneCards {
    texture_layout: wgpu::BindGroupLayout,
    backdrop: wgpu::RenderPipeline,
    foreground: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    ink: Option<InkTarget>,
    buffer: Option<wgpu::Buffer>,
    cards: Vec<Card>,
    prepared: Option<(BackgroundStyle, Option<PaneFocus>)>,
}

struct InkTarget {
    size: (u32, u32),
    view: wgpu::TextureView,
    bind: wgpu::BindGroup,
}

impl PaneCards {
    pub fn new(surface: &GpuSurface) -> Self {
        let device = &surface.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pane card surfaces"),
            source: wgpu::ShaderSource::Wgsl(include_str!("pane_cards/surface.wgsl").into()),
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pane card terminal ink"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pane card surfaces"),
            bind_group_layouts: &[Some(&texture_layout)],
            immediate_size: 0,
        });
        let pipeline = |fragment| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("pane card surfaces"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("quad"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Card>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
                            4 => Float32x4, 5 => Float32, 6 => Float32x4, 7 => Float32
                        ],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(surface.format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            backdrop: pipeline("backdrop"),
            foreground: pipeline("foreground"),
            composite: pipeline("composite"),
            texture_layout,
            ink: None,
            buffer: None,
            cards: Vec::new(),
            prepared: None,
        }
    }

    pub fn prepare(
        &mut self,
        surface: &GpuSurface,
        style: BackgroundStyle,
        card_style: CardStyle,
        focus: Option<&PaneFocus>,
        split: SplitLayers<'_>,
    ) {
        let size = style.placement.viewport;
        if self.ink.as_ref().is_none_or(|ink| ink.size != size) {
            self.ink = Some(InkTarget::new(surface, &self.texture_layout, size));
        }
        let moving = !split.backgrounds.is_empty();
        if !moving
            && self
                .prepared
                .as_ref()
                .is_some_and(|(last, pane)| *last == style && pane.as_ref() == focus)
        {
            return;
        }
        self.cards.clear();
        append_cards(&mut self.cards, style, card_style, focus, split);
        self.prepared = (!moving).then(|| (style, focus.cloned()));

        let bytes = bytemuck::cast_slice(&self.cards);
        if !bytes.is_empty() {
            let size = bytes.len() as u64;
            if self
                .buffer
                .as_ref()
                .is_none_or(|buffer| buffer.size() < size)
            {
                self.buffer = Some(surface.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pane card instances"),
                    size: size.next_power_of_two(),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::VERTEX,
                    mapped_at_creation: false,
                }));
            }
            surface
                .queue
                .write_buffer(self.buffer.as_ref().unwrap(), 0, bytes);
        }
    }

    pub fn ink_view(&self) -> &wgpu::TextureView {
        &self.ink.as_ref().unwrap().view
    }

    pub fn draw_backdrop(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw(pass, &self.backdrop);
    }

    pub fn draw_content(&self, pass: &mut wgpu::RenderPass<'_>, layered: bool) {
        let pipeline = if layered {
            &self.foreground
        } else {
            &self.composite
        };
        self.draw(pass, pipeline);
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline) {
        if let Some(buffer) = self.buffer.as_ref().filter(|_| !self.cards.is_empty()) {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.ink.as_ref().unwrap().bind, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..self.cards.len() as u32);
        }
    }
}

impl InkTarget {
    fn new(surface: &GpuSurface, layout: &wgpu::BindGroupLayout, size: (u32, u32)) -> Self {
        let texture = surface.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pane card terminal ink"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: surface.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind = surface
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pane card terminal ink"),
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            });
        Self { size, view, bind }
    }
}
