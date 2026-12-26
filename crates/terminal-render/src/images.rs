use laztty_display::{Image, ImageLayer, ImagePlacement};
use lru::LruCache;
use rune::{Cx, El, Env, ImageFilter, Pixels, PixelsWrap, Runtime, el, image::pixels::max_side};

mod placement;
use placement::Projection;

/// Image placement projected into the window's physical pixels.
pub struct PaneImage {
    pub pane_id: u64,
    pub placement: ImagePlacement,
    /// Already includes the placement offset and this pane's scroll phase.
    pub origin: (i64, i64),
    /// Content rectangle of the pane in x, y, width, height order.
    pub clip: [u32; 4],
}

// Bound source storage as well as the number of tiny textures and placements.
const TEXTURE_BYTES: usize = laztty_display::MAX_FRAME_IMAGE_BYTES;
const TEXTURE_COUNT: usize = 512;
const PLACEMENT_COUNT: usize = 16_384;

const LAYERS: [ImageLayer; 3] = [
    ImageLayer::BelowBackground,
    ImageLayer::BelowText,
    ImageLayer::AboveText,
];

#[derive(Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
struct TextureKey {
    pane: u64,
    generation: u64,
}

struct CachedTexture {
    tiles: Vec<Tile>,
    bytes: usize,
    last_drawn: u64,
}

struct Tile {
    source: [u32; 4],
    pixels: Pixels,
}

#[derive(PartialEq)]
struct ImageDraw {
    layer: ImageLayer,
    key: TextureKey,
    projection: Projection,
}

#[derive(Default)]
struct ImageScene {
    viewport: (f32, f32),
    tiles: Vec<PaintTile>,
}

struct PaintTile {
    pixels: Pixels,
    rect: [f32; 4],
    whole: [f32; 4],
    layer: ImageLayer,
    filter: ImageFilter,
}

fn image_scene(scene: &ImageScene, _: &mut Cx<ImageScene>) -> El {
    el().size(scene.viewport.0, scene.viewport.1)
        .children(scene.tiles.iter().map(|tile| {
            let [x, y, width, height] = tile.rect;
            el().absolute(x, y)
                .size(width, height)
                .mark(mark(tile.layer))
                .pixels_wrap(&tile.pixels, tile.whole, PixelsWrap::Extend)
                .image_filter(tile.filter)
        }))
}

fn mark(layer: ImageLayer) -> u32 {
    // Rune reserves zero for unmarked instances.
    layer as u32 + 1
}

pub(crate) struct ImageRenderer {
    gpu: rune::render::Renderer,
    scene: Runtime<ImageScene>,
    textures: LruCache<TextureKey, CachedTexture>,
    bytes: usize,
    frame: u64,
    draws: Vec<ImageDraw>,
    next_draws: Vec<ImageDraw>,
    viewport: (u32, u32),
    tile_side: u32,
    cache_changed: bool,
}

impl ImageRenderer {
    pub(crate) fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let gpu = rune::render::Renderer::new(device, format);
        let mut scene = Runtime::new(
            ImageScene::default(),
            image_scene,
            (1., 1.),
            Env::new(true, 1.),
        );
        scene.set_transparent(true);
        scene.track_marks = true;
        Self {
            gpu,
            scene,
            textures: LruCache::unbounded(),
            bytes: 0,
            frame: 0,
            draws: Vec::new(),
            next_draws: Vec::new(),
            viewport: (0, 0),
            tile_side: max_side(),
            cache_changed: false,
        }
    }

    pub(crate) fn forget_pane(&mut self, pane: u64) {
        let keys: Vec<_> = self
            .textures
            .iter()
            .filter(|(key, _)| key.pane == pane)
            .map(|(&key, _)| key)
            .collect();
        for key in &keys {
            if let Some(texture) = self.textures.pop(key) {
                self.bytes -= texture.bytes;
            }
        }
        self.cache_changed |= !keys.is_empty();
    }

    pub(crate) fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        viewport: (u32, u32),
        images: &[PaneImage],
    ) {
        let tile_side = max_side();
        if tile_side != self.tile_side {
            self.textures.clear();
            self.bytes = 0;
            self.tile_side = tile_side;
            self.cache_changed = true;
        }
        self.frame += 1;
        let mut draws = std::mem::take(&mut self.next_draws);
        draws.clear();
        let max_dimension = device.limits().max_texture_dimension_2d;

        // Preserve Ghostty's order within each pane and layer. Admit the
        // foreground first so it stays visible when a frame reaches a limit.
        'layers: for layer in LAYERS.into_iter().rev() {
            for image in images
                .iter()
                .rev()
                .filter(|image| image.placement.layer == layer)
            {
                if draws.len() == PLACEMENT_COUNT {
                    break 'layers;
                }
                let Some(projection) = Projection::clipped(image, viewport) else {
                    continue;
                };
                let bitmap = &image.placement.image;
                let key = TextureKey {
                    pane: image.pane_id,
                    generation: bitmap.generation,
                };
                if self.cache_texture(key, bitmap, max_dimension) {
                    draws.push(ImageDraw {
                        layer,
                        key,
                        projection,
                    });
                }
            }
        }
        draws.reverse();
        if self.cache_changed || self.draws != draws || self.viewport != viewport {
            self.viewport = viewport;
            std::mem::swap(&mut self.draws, &mut draws);
            // A viewport change alone has no GPU work when both scenes are empty.
            if self.cache_changed || !self.draws.is_empty() || !draws.is_empty() {
                self.prepare_scene(device, queue);
            }
            self.cache_changed = false;
        }
        self.next_draws = draws;
    }

    fn prepare_scene(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
        let viewport = (self.viewport.0 as f32, self.viewport.1 as f32);
        self.scene.set_viewport(viewport, 1.);
        self.scene.update(|scene, tx| {
            scene.viewport = viewport;
            scene.tiles.clear();
            for draw in &self.draws {
                let Some(texture) = self.textures.peek(&draw.key) else {
                    continue;
                };
                // Rune clamps to the whole texture, not a KGP source subrect.
                // Preserve exact texels when a crop would bleed or a tile lacks its neighbour.
                let filter = if texture.tiles.len() == 1 && draw.projection.linear_safe {
                    ImageFilter::Linear
                } else {
                    ImageFilter::Nearest
                };
                scene.tiles.extend(texture.tiles.iter().filter_map(|tile| {
                    let (rect, whole) = draw.projection.tile(tile.source)?;
                    Some(PaintTile {
                        pixels: tile.pixels.clone(),
                        rect,
                        whole,
                        layer: draw.layer,
                        filter,
                    })
                }));
            }
            tx.instant();
        });

        // Retain the admitted generations even when they scroll off screen
        // or their tab is hidden. Rune handles dirty uploads and atlas storage.
        for tile in self.textures.iter().flat_map(|(_, texture)| &texture.tiles) {
            let [_, _, width, height] = tile.source;
            self.scene.images.place_at_filtered(
                &tile.pixels,
                [width as f32, height as f32],
                None,
                ImageFilter::Linear,
            );
        }
        self.scene.frame(0.);
        let runtime = &mut self.scene;
        if self.cache_changed {
            runtime.images.rest();
        }
        self.gpu.prepare(
            device,
            queue,
            &mut runtime.text.atlas,
            &runtime.instances,
            self.viewport,
        );
        self.gpu.upload_images(device, queue, &mut runtime.images);
    }

    pub(crate) fn has_draws(&self) -> bool {
        !self.scene.instances.is_empty()
    }

    pub(crate) fn draws_below_background(&self) -> bool {
        self.scene.marks.first() == Some(&mark(ImageLayer::BelowBackground))
    }

    pub(crate) fn draw(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        viewport: (u32, u32),
        layer: ImageLayer,
    ) {
        let mark = mark(layer);
        let first = self.scene.marks.partition_point(|&current| current < mark);
        let end = self.scene.marks.partition_point(|&current| current <= mark);
        if first < end {
            pass.set_scissor_rect(0, 0, viewport.0, viewport.1);
            // The image scene emits only flat pixel primitives. Each range
            // is drawn in the matching terminal composition band.
            self.gpu
                .draw_range(pass, self.gpu.format(), first as u32..end as u32);
        }
    }

    fn cache_texture(&mut self, key: TextureKey, image: &Image, max_dimension: u32) -> bool {
        // Ghostty's generations are process-wide and aren't reused. The
        // corresponding decoded Arc can be rebuilt when it scrolls into view.
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.last_drawn = self.frame;
            return true;
        }
        let Some(bytes) = texture_bytes(image, max_dimension) else {
            return false;
        };
        while self.bytes > TEXTURE_BYTES - bytes || self.textures.len() == TEXTURE_COUNT {
            let Some((_, oldest)) = self.textures.peek_lru() else {
                return false;
            };
            if oldest.last_drawn == self.frame {
                return false;
            }
            let (_, evicted) = self.textures.pop_lru().expect("peek_lru found an entry");
            self.bytes -= evicted.bytes;
        }
        self.textures.put(
            key,
            CachedTexture {
                tiles: Tile::from_image(image, self.tile_side),
                bytes,
                last_drawn: self.frame,
            },
        );
        self.bytes += bytes;
        true
    }
}

fn texture_bytes(image: &Image, max_dimension: u32) -> Option<usize> {
    let (w, h) = (image.width, image.height);
    if w == 0 || h == 0 || w > max_dimension || h > max_dimension {
        return None;
    }
    let bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    (bytes <= TEXTURE_BYTES && bytes == image.rgba.len()).then_some(bytes)
}

impl Tile {
    fn from_image(image: &Image, tile_side: u32) -> Vec<Self> {
        let (w, h) = (image.width, image.height);
        if w <= tile_side && h <= tile_side {
            return vec![Self {
                source: [0, 0, w, h],
                pixels: Pixels::from_shared(w, h, image.rgba.clone()),
            }];
        }
        // Rune's atlas side limit can be smaller than DX12's. Retain the
        // complete native image by sharing a handle for each atlas-size tile.
        let stride = w as usize * 4;
        let mut tiles = Vec::new();
        for y in (0..h).step_by(tile_side as usize) {
            let height = tile_side.min(h - y);
            for x in (0..w).step_by(tile_side as usize) {
                let width = tile_side.min(w - x);
                let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
                for row in y..y + height {
                    let start = row as usize * stride + x as usize * 4;
                    rgba.extend_from_slice(&image.rgba[start..start + width as usize * 4]);
                }
                tiles.push(Self {
                    source: [x, y, width, height],
                    pixels: Pixels::from_rgba(width, height, rgba),
                });
            }
        }
        tiles
    }
}

#[cfg(test)]
mod tests;
