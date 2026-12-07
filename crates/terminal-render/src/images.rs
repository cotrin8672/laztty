use laztty_core::{Image, ImageLayer, ImagePlacement};
use std::collections::HashMap;

/// Image placement projected into the window's physical pixels.
pub struct PaneImage {
    pub pane_id: u64,
    pub placement: ImagePlacement,
    /// Already includes the placement offset and this pane's scroll phase.
    pub origin: (i64, i64),
    /// Content rectangle of the pane in x, y, width, height order.
    pub clip: [u32; 4],
}

// Match Sugarloaf's per-window texture budget. Also bound tiny texture and
// placement counts independently of their RGBA storage size.
const TEXTURE_BYTES: usize = 256 << 20;
const TEXTURE_COUNT: usize = 512;
const PLACEMENT_COUNT: usize = 16_384;

#[derive(Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
struct TextureKey {
    pane: u64,
    generation: u64,
}

struct CachedTexture {
    bind_group: wgpu::BindGroup,
    bytes: usize,
    last_drawn: u64,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ImageQuad {
    dest: [f32; 4],
    uv: [f32; 4],
}

pub(crate) struct ImageRenderer {
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    texture_layout: wgpu::BindGroupLayout,
    textures: HashMap<TextureKey, CachedTexture>,
    bytes: usize,
    frame: u64,
    draws: Vec<(ImageLayer, TextureKey)>,
    quads: Vec<ImageQuad>,
    vertices: Option<wgpu::Buffer>,
    #[cfg(test)]
    uploads: usize,
}

impl ImageRenderer {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Kitty image texture layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Kitty image pipeline layout"),
            bind_group_layouts: &[Some(&texture_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("images.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Kitty image pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<ImageQuad>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        // The default sampler uses nearest pixels and clamps at the image edges.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
        Self {
            pipeline,
            sampler,
            texture_layout,
            textures: HashMap::new(),
            bytes: 0,
            frame: 0,
            draws: Vec::new(),
            quads: Vec::new(),
            vertices: None,
            #[cfg(test)]
            uploads: 0,
        }
    }

    pub(crate) fn forget_pane(&mut self, pane: u64) {
        self.textures.retain(|key, texture| {
            if key.pane == pane {
                self.bytes -= texture.bytes;
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport: (u32, u32),
        images: &[PaneImage],
    ) {
        self.frame += 1;
        self.draws.clear();
        self.quads.clear();
        // Preserve the native ordering inside each pane and layer. Admission
        // starts at the top so a crowded frame keeps its foreground images.
        'layers: for layer in [
            ImageLayer::AboveText,
            ImageLayer::BelowText,
            ImageLayer::BelowBackground,
        ] {
            for image in images
                .iter()
                .rev()
                .filter(|image| image.placement.layer == layer)
            {
                if self.draws.len() == PLACEMENT_COUNT {
                    break 'layers;
                }
                let Some(quad) = ImageQuad::clipped(image, viewport) else {
                    continue;
                };
                let key = TextureKey {
                    pane: image.pane_id,
                    generation: image.placement.image.generation,
                };
                if self.cache_texture(device, queue, key, &image.placement.image) {
                    self.draws.push((layer, key));
                    self.quads.push(quad);
                }
            }
        }
        if self.draws.is_empty() {
            return;
        }
        self.draws.reverse();
        self.quads.reverse();
        let data = bytemuck::cast_slice(&self.quads);
        let bytes = data.len() as u64;
        if self
            .vertices
            .as_ref()
            .is_none_or(|buffer| buffer.size() < bytes)
        {
            self.vertices = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Kitty image placements"),
                size: bytes.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        queue.write_buffer(self.vertices.as_ref().unwrap(), 0, data);
    }

    pub(crate) fn has_draws(&self) -> bool {
        !self.draws.is_empty()
    }

    pub(crate) fn draws_below_background(&self) -> bool {
        self.draws
            .first()
            .is_some_and(|(layer, _)| *layer == ImageLayer::BelowBackground)
    }

    pub(crate) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        viewport: (u32, u32),
        layer: ImageLayer,
    ) {
        let first = self.draws.partition_point(|(current, _)| *current < layer);
        let end = self.draws.partition_point(|(current, _)| *current <= layer);
        let Some(vertices) = self.vertices.as_ref().filter(|_| first < end) else {
            return;
        };
        pass.set_scissor_rect(0, 0, viewport.0, viewport.1);
        pass.set_pipeline(&self.pipeline);
        pass.set_vertex_buffer(0, vertices.slice(..));
        for (i, (_, key)) in (first as u32..).zip(&self.draws[first..end]) {
            pass.set_bind_group(0, &self.textures[key].bind_group, &[]);
            pass.draw(0..4, i..i + 1);
        }
    }

    fn cache_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: TextureKey,
        image: &Image,
    ) -> bool {
        // Ghostty's generations are process-wide and aren't reused. The
        // corresponding decoded Arc can be rebuilt when it scrolls into view.
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.last_drawn = self.frame;
            return true;
        }
        let Some(extent) = texture_extent(image, device.limits().max_texture_dimension_2d) else {
            return false;
        };
        let bytes = image.rgba.len();
        while self.bytes > TEXTURE_BYTES - bytes || self.textures.len() == TEXTURE_COUNT {
            let Some((&oldest, _)) = self
                .textures
                .iter()
                .filter(|(_, texture)| texture.last_drawn != self.frame)
                .min_by_key(|(key, texture)| (texture.last_drawn, **key))
            else {
                return false;
            };
            self.bytes -= self.textures.remove(&oldest).unwrap().bytes;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kitty image"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: Some(image.height),
            },
            extent,
        );
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Kitty image texture"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.textures.insert(
            key,
            CachedTexture {
                bind_group,
                bytes,
                last_drawn: self.frame,
            },
        );
        self.bytes += bytes;
        #[cfg(test)]
        {
            self.uploads += 1;
        }
        true
    }
}

fn texture_extent(image: &Image, max_dimension: u32) -> Option<wgpu::Extent3d> {
    let width = image.width;
    let height = image.height;
    if width == 0 || height == 0 || width > max_dimension || height > max_dimension {
        return None;
    }
    let stride = width.checked_mul(4)? as usize;
    let bytes = stride.checked_mul(height as usize)?;
    (bytes <= TEXTURE_BYTES && bytes == image.rgba.len()).then_some(wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    })
}

impl ImageQuad {
    fn clipped(image: &PaneImage, (width, height): (u32, u32)) -> Option<Self> {
        let [sw, sh] = image.placement.size;
        let [sx, sy, crop_w, crop_h] = image.placement.source;
        let bitmap = &image.placement.image;
        if sw == 0
            || sh == 0
            || crop_w == 0
            || crop_h == 0
            || sx.checked_add(crop_w)? > bitmap.width
            || sy.checked_add(crop_h)? > bitmap.height
        {
            return None;
        }
        let [x, y, w, h] = image.clip;
        let (ox, oy) = image.origin;
        let left = ox.max(i64::from(x));
        let top = oy.max(i64::from(y));
        let right = ox
            .saturating_add(i64::from(sw))
            .min(i64::from(x) + i64::from(w))
            .min(i64::from(width));
        let bottom = oy
            .saturating_add(i64::from(sh))
            .min(i64::from(y) + i64::from(h))
            .min(i64::from(height));
        if left >= right || top >= bottom {
            return None;
        }
        let dest_x = |x| (2. * x as f64 / f64::from(width) - 1.) as f32;
        let dest_y = |y| (1. - 2. * y as f64 / f64::from(height)) as f32;
        let source_x = |x| {
            ((f64::from(sx) + (x - ox) as f64 * f64::from(crop_w) / f64::from(sw))
                / f64::from(bitmap.width)) as f32
        };
        let source_y = |y| {
            ((f64::from(sy) + (y - oy) as f64 * f64::from(crop_h) / f64::from(sh))
                / f64::from(bitmap.height)) as f32
        };
        Some(Self {
            dest: [dest_x(left), dest_y(top), dest_x(right), dest_y(bottom)],
            uv: [
                source_x(left),
                source_y(top),
                source_x(right),
                source_y(bottom),
            ],
        })
    }
}

#[cfg(test)]
mod tests;
