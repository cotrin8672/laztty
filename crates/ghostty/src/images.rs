use crate::{Image, ImageLayer, ImagePlacement, Terminal};
use libghostty_vt::{
    kitty::graphics::{Graphics, ImageFormat},
    render::{ImageIteration, ImageIterator, ImageLayer as NativeLayer, ImageProtocol, Snapshot},
};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct RenderImages {
    iterator: Option<ImageIterator<'static>>,
    placement_generation: Option<u64>,
    placements: Vec<ImagePlacement>,
}

impl RenderImages {
    pub(crate) fn capture(
        &mut self,
        state: &Snapshot<'static, '_>,
        terminal: &Terminal,
    ) -> Option<Vec<ImagePlacement>> {
        let generation = state.image_placements_generation().ok()?;
        if self.placement_generation == Some(generation) {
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
        let mut graphics = None;
        let mut placements = Vec::new();
        while let Some(placement) = iterator.next() {
            if let Some(placement) = image_placement(terminal, placement, &mut cache, &mut graphics)
            {
                placements.push(placement);
            }
        }
        placements.sort_by_key(|placement| (placement.layer, placement.z, placement.image.id));
        self.placement_generation = Some(generation);
        self.placements = placements;
        Some(self.placements.clone())
    }
}

fn image_placement<'t>(
    terminal: &'t Terminal,
    placement: &ImageIteration<'_, '_>,
    cache: &mut HashMap<u64, Image>,
    graphics: &mut Option<Option<Graphics<'t>>>,
) -> Option<ImagePlacement> {
    if !matches!(placement.protocol(), Ok(ImageProtocol::Kitty)) {
        return None;
    }
    let generation = placement.image_generation().ok()?;
    let image = if let Some(image) = cache.get(&generation) {
        image.clone()
    } else {
        let graphics = graphics.get_or_insert_with(|| terminal.inner.kitty_graphics().ok());
        let image = pixels(graphics.as_ref()?, placement.image_id().ok()?, generation)?;
        cache.insert(generation, image.clone());
        image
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
    Some(ImagePlacement {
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
    })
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
