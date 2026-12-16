use crate::{Image, ImageLayer, ImagePlacement, Terminal};
use libghostty_vt::{
    kitty::graphics::{Graphics, ImageFormat},
    render::{ImageIteration, ImageIterator, ImageLayer as NativeLayer, ImageProtocol, Snapshot},
};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const MAX_RETAINED_IMAGE_BYTES: usize = 16 << 20;
const MAX_RETAINED_IMAGES: usize = 512;

#[derive(Default)]
pub(crate) struct RenderImages {
    iterator: Option<ImageIterator<'static>>,
    placement_generation: Option<u64>,
    placements: Vec<ImagePlacement>,
    storage_generation: Option<u64>,
    retained: HashMap<u64, Image>,
}

impl RenderImages {
    pub(crate) fn trim_stale(&mut self, terminal: &Terminal) {
        if self.retained.is_empty() && self.placements.is_empty() {
            return;
        }
        let mut graphics = None;
        let generation = graphics_generation(terminal, &mut graphics);
        if generation.is_some() && generation == self.storage_generation {
            return;
        }

        // With demand-driven views, stale Rust copies must not keep deleted
        // native images alive until the next time this pane is displayed.
        self.retained.clear();
        let graphics = graphics.flatten();
        let count = self.placements.len();
        self.placements.retain(|placement| {
            graphics
                .as_ref()
                .and_then(|graphics| graphics.image(placement.image.id))
                .and_then(|native| native.generation().ok())
                == Some(placement.image.generation)
        });
        if self.placements.len() != count {
            self.placement_generation = None;
        }
        self.storage_generation = generation;
    }

    pub(crate) fn capture(
        &mut self,
        state: &Snapshot<'static, '_>,
        terminal: &Terminal,
    ) -> Option<Vec<ImagePlacement>> {
        let generation = state.image_placements_generation().ok()?;
        let unchanged = self.placement_generation == Some(generation);
        let mut graphics = None;
        let storage_generation =
            if !self.retained.is_empty() || (!unchanged && !self.placements.is_empty()) {
                graphics_generation(terminal, &mut graphics)
            } else {
                None
            };
        // Scrolling can change the placements without changing native storage.
        // Discard hidden pixels on native mutations, including screen switches.
        let same_storage =
            storage_generation.is_some() && self.storage_generation == storage_generation;
        if !same_storage {
            self.retained.clear();
        }
        if unchanged {
            return Some(self.placements.clone());
        }
        let iterator = match &mut self.iterator {
            Some(iterator) => iterator,
            slot => slot.insert(ImageIterator::new().ok()?),
        };
        let mut iterator = iterator.update(state).ok()?;
        // Reuse pixels when a placement moves but still shows the same image.
        let mut cache: HashMap<_, _> = self
            .placements
            .iter()
            .map(|placement| (placement.image.generation, placement.image.clone()))
            .collect();
        let mut placements = Vec::new();
        while let Some(placement) = iterator.next() {
            if let Some(placement) = image_placement(
                terminal,
                placement,
                &mut cache,
                &self.retained,
                &mut graphics,
            ) {
                placements.push(placement);
            }
        }
        placements.sort_by_key(|placement| (placement.layer, placement.z, placement.image.id));
        if same_storage {
            for placement in &placements {
                let generation = &placement.image.generation;
                cache.remove(generation);
                self.retained.remove(generation);
            }
            // Only keep pixels from the most recent capture that lost visibility.
            if !cache.is_empty() {
                self.retain_departed(cache);
            }
        }
        self.storage_generation = if !placements.is_empty() && storage_generation.is_none() {
            graphics_generation(terminal, &mut graphics)
        } else {
            storage_generation
        };
        self.placement_generation = Some(generation);
        self.placements = placements;
        Some(self.placements.clone())
    }

    fn retain_departed(&mut self, mut departed: HashMap<u64, Image>) {
        self.retained.clear();
        let mut remaining = MAX_RETAINED_IMAGE_BYTES;
        for placement in &self.placements {
            if self.retained.len() == MAX_RETAINED_IMAGES {
                break;
            }
            if let Some(image) = departed.remove(&placement.image.generation)
                && image.rgba.len() <= remaining
            {
                remaining -= image.rgba.len();
                self.retained.insert(image.generation, image);
            }
        }
    }
}

fn graphics_generation<'t>(
    terminal: &'t Terminal,
    graphics: &mut Option<Option<Graphics<'t>>>,
) -> Option<u64> {
    graphics
        .get_or_insert_with(|| terminal.inner.kitty_graphics().ok())
        .as_ref()?
        .generation()
        .ok()
}

fn image_placement<'t>(
    terminal: &'t Terminal,
    placement: &ImageIteration<'_, '_>,
    cache: &mut HashMap<u64, Image>,
    retained: &HashMap<u64, Image>,
    graphics: &mut Option<Option<Graphics<'t>>>,
) -> Option<ImagePlacement> {
    if !matches!(placement.protocol(), Ok(ImageProtocol::Kitty)) {
        return None;
    }
    let generation = placement.image_generation().ok()?;
    let entry = cache.entry(generation);
    let image = match &entry {
        Entry::Occupied(image) => image.get().clone(),
        Entry::Vacant(_) => {
            let id = placement.image_id().ok()?;
            if let Some(image) = retained.get(&generation).filter(|image| image.id == id) {
                image.clone()
            } else {
                let graphics = graphics.get_or_insert_with(|| terminal.inner.kitty_graphics().ok());
                pixels(graphics.as_ref()?, id, generation)?
            }
        }
    };
    let layer = match placement.layer().ok()? {
        NativeLayer::BelowBackground => ImageLayer::BelowBackground,
        NativeLayer::BelowText => ImageLayer::BelowText,
        NativeLayer::AboveText => ImageLayer::AboveText,
    };
    let size = [
        placement.pixel_width().ok()?,
        placement.pixel_height().ok()?,
    ];
    let x = placement.source_x().ok()?;
    let y = placement.source_y().ok()?;
    let width = placement.source_width().ok()?;
    let height = placement.source_height().ok()?;
    if size.contains(&0)
        || width == 0
        || height == 0
        || x.checked_add(width)? > image.width
        || y.checked_add(height)? > image.height
    {
        return None;
    }
    let placement = ImagePlacement {
        image,
        layer,
        z: placement.z().ok()?,
        col: placement.viewport_col().ok()?,
        row: placement.viewport_row().ok()?,
        offset: [
            placement.cell_offset_x().ok()?,
            placement.cell_offset_y().ok()?,
        ],
        size,
        source: [x, y, width, height],
    };
    if let Entry::Vacant(entry) = entry {
        entry.insert(placement.image.clone());
    }
    Some(placement)
}

fn pixels(graphics: &Graphics<'_>, id: u32, generation: u64) -> Option<Image> {
    let image = graphics.image(id)?;
    let width = image.width().ok()?;
    let height = image.height().ok()?;
    let channels = match image.format().ok()? {
        ImageFormat::Gray => 1,
        ImageFormat::GrayAlpha => 2,
        ImageFormat::Rgb => 3,
        ImageFormat::Rgba => 4,
        _ => return None,
    };
    let area = (width as usize).checked_mul(height as usize)?;
    let pixels = image.data().ok()??;
    if area == 0 || area.checked_mul(channels)? != pixels.len() {
        return None;
    }
    let rgba = if channels == 4 {
        Arc::from(pixels)
    } else {
        let mut converted = Vec::new();
        converted.try_reserve_exact(area.checked_mul(4)?).ok()?;
        for pixel in pixels.chunks_exact(channels) {
            let rgba = match pixel {
                [gray] => [*gray, *gray, *gray, 255],
                [gray, alpha] => [*gray, *gray, *gray, *alpha],
                [r, g, b] => [*r, *g, *b, 255],
                _ => return None,
            };
            converted.extend_from_slice(&rgba);
        }
        Arc::from(converted)
    };
    Some(Image {
        id,
        generation,
        width,
        height,
        rgba,
    })
}

impl Terminal {
    pub fn tick_image_animation(&mut self, now: Instant) -> Option<Instant> {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let epoch = *EPOCH.get_or_init(|| now);
        let now_ms = u64::try_from(now.saturating_duration_since(epoch).as_millis()).ok()?;
        let next_ms = self
            .inner
            .kitty_graphics()
            .ok()?
            .tick_animation(now_ms)
            .ok()??;
        epoch.checked_add(Duration::from_millis(next_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_images_respect_pixel_and_count_budgets() {
        let placement = |generation, rgba: Arc<[u8]>, width, height| ImagePlacement {
            image: Image {
                id: generation as u32,
                generation,
                width,
                height,
                rgba,
            },
            layer: ImageLayer::AboveText,
            z: 0,
            col: 0,
            row: 0,
            offset: [0; 2],
            size: [width, height],
            source: [0, 0, width, height],
        };
        let mut images = RenderImages::default();
        let max_size = placement(1, vec![0; MAX_RETAINED_IMAGE_BYTES].into(), 4096, 1024);
        images.placements = vec![
            max_size.clone(),
            max_size,
            placement(2, Arc::from([1; 4]), 1, 1),
        ];
        let departed = |images: &RenderImages| {
            images
                .placements
                .iter()
                .map(|placement| (placement.image.generation, placement.image.clone()))
                .collect()
        };
        images.retain_departed(departed(&images));
        assert_eq!(images.retained.len(), 1);
        assert_eq!(images.retained[&1].rgba.len(), MAX_RETAINED_IMAGE_BYTES);

        images.placements = (1..=MAX_RETAINED_IMAGES as u64 + 1)
            .map(|generation| placement(generation, Arc::from([1; 4]), 1, 1))
            .collect();
        images.retain_departed(departed(&images));
        assert_eq!(images.retained.len(), MAX_RETAINED_IMAGES);
        assert!(
            !images
                .retained
                .contains_key(&(MAX_RETAINED_IMAGES as u64 + 1))
        );
    }
}
