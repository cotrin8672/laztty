use super::{Terminal, native::NativeTerminal};
use crate::{Image, ImageLayer, ImagePlacement};
use ghostty_vt_rs_sys as vt;
use std::{
    collections::HashMap,
    ptr::{NonNull, from_mut, null, null_mut},
    slice,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct RenderImages {
    iterator: Option<ImageIterator>,
    placement_generation: Option<u64>,
    placements: Vec<ImagePlacement>,
}

impl RenderImages {
    /// # Safety
    ///
    /// The state must be a current render snapshot of this live terminal.
    pub(super) unsafe fn capture(
        &mut self,
        state: vt::RenderState,
        terminal: &NativeTerminal,
    ) -> Option<Vec<ImagePlacement>> {
        use vt::RenderStateData as Data;
        let mut generation = 0u64;
        // SAFETY: IMAGE_PLACEMENTS_GENERATION writes the declared uint64_t.
        if unsafe {
            vt::ghostty_render_state_get(
                state,
                Data::IMAGE_PLACEMENTS_GENERATION,
                from_mut(&mut generation).cast(),
            )
        } != vt::Result::SUCCESS
        {
            return None;
        }
        if self.placement_generation == Some(generation) {
            return Some(self.placements.clone());
        }

        let iterator = match &mut self.iterator {
            Some(iterator) => iterator,
            slot => slot.insert(ImageIterator::new()?),
        };
        let mut raw = iterator.0.as_ptr();
        // SAFETY: IMAGE_ITERATOR populates this handle with the current snapshot.
        if unsafe {
            vt::ghostty_render_state_get(state, Data::IMAGE_ITERATOR, from_mut(&mut raw).cast())
        } != vt::Result::SUCCESS
        {
            return None;
        }

        // Reuse unchanged pixels even when the list changes due to layout or scrolling.
        let mut cache: HashMap<_, _> = self
            .placements
            .iter()
            .map(|placement| (placement.image.generation, placement.image.clone()))
            .collect();
        let mut graphics = None;
        let mut placements = Vec::new();
        // SAFETY: The iterator borrows this render state until the next update.
        while unsafe { vt::ghostty_render_state_image_iterator_next(raw) } {
            let Some(placement) = NativePlacement::read(iterator) else {
                continue;
            };
            let image = if let Some(image) = cache.get(&placement.generation) {
                image.clone()
            } else {
                let storage = graphics.get_or_insert_with(|| KittyGraphics::new(terminal));
                let Some(image) = storage
                    .as_ref()
                    .and_then(|storage| storage.pixels(placement.id, placement.generation))
                else {
                    continue;
                };
                cache.insert(image.generation, image.clone());
                image
            };
            if let Some(placement) = placement.project(image) {
                placements.push(placement);
            }
        }
        placements.sort_by_key(|placement| (placement.layer, placement.z, placement.image.id));
        let output = placements.clone();
        self.placements = placements;
        self.placement_generation = Some(generation);
        Some(output)
    }
}

struct ImageIterator(NonNull<vt::RenderStateImageIteratorImpl>);

impl ImageIterator {
    fn new() -> Option<Self> {
        let mut raw = null_mut();
        // SAFETY: Pass a writable handle slot and use the default allocator.
        let status = unsafe { vt::ghostty_render_state_image_iterator_new(null(), &mut raw) };
        if status != vt::Result::SUCCESS {
            return None;
        }
        Some(Self(NonNull::new(raw)?))
    }
}

impl Drop for ImageIterator {
    fn drop(&mut self) {
        // SAFETY: This is the sole owner of the iterator.
        unsafe { vt::ghostty_render_state_image_iterator_free(self.0.as_ptr()) };
    }
}

#[derive(Default)]
struct NativePlacement {
    protocol: vt::ImageProtocol::Type,
    id: u32,
    generation: u64,
    layer: vt::ImageLayer::Type,
    z: i32,
    col: i32,
    row: i32,
    offset: [u32; 2],
    size: [u32; 2],
    source: [u32; 4],
}

impl NativePlacement {
    fn read(iterator: &ImageIterator) -> Option<Self> {
        use vt::RenderStateImageData as Data;
        const KEYS: [Data::Type; 15] = [
            Data::PROTOCOL,
            Data::IMAGE_ID,
            Data::IMAGE_GENERATION,
            Data::LAYER,
            Data::Z,
            Data::VIEWPORT_COL,
            Data::VIEWPORT_ROW,
            Data::CELL_OFFSET_X,
            Data::CELL_OFFSET_Y,
            Data::PIXEL_WIDTH,
            Data::PIXEL_HEIGHT,
            Data::SOURCE_X,
            Data::SOURCE_Y,
            Data::SOURCE_WIDTH,
            Data::SOURCE_HEIGHT,
        ];
        let mut placement = Self::default();
        let Self {
            protocol,
            id,
            generation,
            layer,
            z,
            col,
            row,
            offset: [offset_x, offset_y],
            size: [width, height],
            source: [source_x, source_y, source_width, source_height],
        } = &mut placement;
        let mut values: [_; KEYS.len()] = [
            from_mut(protocol).cast(),
            from_mut(id).cast(),
            from_mut(generation).cast(),
            from_mut(layer).cast(),
            from_mut(z).cast(),
            from_mut(col).cast(),
            from_mut(row).cast(),
            from_mut(offset_x).cast(),
            from_mut(offset_y).cast(),
            from_mut(width).cast(),
            from_mut(height).cast(),
            from_mut(source_x).cast(),
            from_mut(source_y).cast(),
            from_mut(source_width).cast(),
            from_mut(source_height).cast(),
        ];
        // SAFETY: The iterator is positioned on a live snapshot. Each key
        // pairs with its documented C type at the same index.
        let status = unsafe {
            vt::ghostty_render_state_image_get_multi(
                iterator.0.as_ptr(),
                KEYS.len(),
                KEYS.as_ptr(),
                values.as_mut_ptr(),
                null_mut(),
            )
        };
        (status == vt::Result::SUCCESS && placement.protocol == vt::ImageProtocol::KITTY)
            .then_some(placement)
    }

    fn project(self, image: Image) -> Option<ImagePlacement> {
        let layer = match self.layer {
            vt::ImageLayer::BELOW_BACKGROUND => ImageLayer::BelowBackground,
            vt::ImageLayer::BELOW_TEXT => ImageLayer::BelowText,
            vt::ImageLayer::ABOVE_TEXT => ImageLayer::AboveText,
            _ => return None,
        };
        let [x, y, width, height] = self.source;
        if self.size.contains(&0)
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
            z: self.z,
            col: self.col,
            row: self.row,
            offset: self.offset,
            size: self.size,
            source: self.source,
        })
    }
}

struct KittyGraphics<'a> {
    raw: NonNull<vt::KittyGraphicsImpl>,
    _terminal: &'a NativeTerminal,
}

impl<'a> KittyGraphics<'a> {
    fn new(terminal: &'a NativeTerminal) -> Option<Self> {
        let mut graphics: vt::KittyGraphics = null_mut();
        // SAFETY: KITTY_GRAPHICS writes a handle borrowed from this terminal.
        let status = unsafe {
            vt::ghostty_terminal_get(
                terminal.raw(),
                vt::TerminalData::KITTY_GRAPHICS,
                from_mut(&mut graphics).cast(),
            )
        };
        if status != vt::Result::SUCCESS {
            return None;
        }
        Some(Self {
            raw: NonNull::new(graphics)?,
            _terminal: terminal,
        })
    }

    fn pixels(&self, id: u32, generation: u64) -> Option<Image> {
        // SAFETY: The storage is live until this terminal is next mutated.
        let image = unsafe { vt::ghostty_kitty_graphics_image(self.raw.as_ptr(), id) };
        if image.is_null() {
            return None;
        }
        use vt::KittyGraphicsImageData as Data;
        const KEYS: [Data::Type; 4] = [Data::WIDTH, Data::HEIGHT, Data::FORMAT, Data::PIXELS];
        let mut width = 0u32;
        let mut height = 0u32;
        let mut format: vt::KittyImageFormat::Type = 0;
        let mut bytes = vt::String {
            ptr: null(),
            len: 0,
        };
        let mut values: [_; KEYS.len()] = [
            from_mut(&mut width).cast(),
            from_mut(&mut height).cast(),
            from_mut(&mut format).cast(),
            from_mut(&mut bytes).cast(),
        ];
        // SAFETY: Every key has the typed out pointer at its corresponding
        // index. The terminal borrow also covers the subsequent pixel copy.
        let status = unsafe {
            vt::ghostty_kitty_graphics_image_get_multi(
                image,
                KEYS.len(),
                KEYS.as_ptr(),
                values.as_mut_ptr(),
                null_mut(),
            )
        };
        if status != vt::Result::SUCCESS || bytes.ptr.is_null() || width == 0 || height == 0 {
            return None;
        }
        let channels = match format {
            vt::KittyImageFormat::GRAY => 1,
            vt::KittyImageFormat::GRAY_ALPHA => 2,
            vt::KittyImageFormat::RGB => 3,
            vt::KittyImageFormat::RGBA => 4,
            _ => return None,
        };
        let area = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        if area.checked_mul(channels)? != bytes.len || bytes.len > isize::MAX as usize {
            return None;
        }
        // SAFETY: Only readable, fully received native pixels are returned
        // above, and this slice doesn't outlive the storage borrow.
        let pixels = unsafe { slice::from_raw_parts(bytes.ptr, bytes.len) };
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
}

impl Terminal {
    pub(crate) fn tick_image_animation(&mut self, now: Instant) -> Option<Instant> {
        if self.hold.is_some() {
            return None;
        }
        let graphics = KittyGraphics::new(&self.native)?;
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let epoch = *EPOCH.get_or_init(|| now);
        let now_ms = u64::try_from(now.saturating_duration_since(epoch).as_millis()).ok()?;
        let mut next_ms = 0u64;
        // SAFETY: &mut self excludes any live image or pixel views of this terminal.
        let status = unsafe {
            vt::ghostty_kitty_graphics_animation_tick(graphics.raw.as_ptr(), now_ms, &mut next_ms)
        };
        if status != vt::Result::SUCCESS {
            return None;
        }
        epoch.checked_add(Duration::from_millis(next_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Size};
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    fn screen() -> Screen {
        let size = Size::new(8, 4).unwrap();
        let mut screen = Screen::new(size).unwrap();
        screen.ghostty.set_cell_size(10, 20);
        screen.ghostty.resize(size).unwrap();
        screen
    }

    fn graphics(screen: &mut Screen, options: &str, pixels: &[u8]) {
        let data = STANDARD.encode(pixels);
        screen.write_output(format!("\x1b_Gq=2,{options};{data}\x1b\\").as_bytes());
    }

    #[test]
    fn fixed_image_tracks_viewport_and_keeps_owned_pixels_after_deletion() {
        let mut screen = screen();
        screen.write_output(b"\x1b[2;3H");
        graphics(
            &mut screen,
            "a=T,i=17,f=24,s=1,v=1,c=1,r=1,C=1,X=2,Y=3,z=-7",
            &[10, 20, 30],
        );
        let frame = screen.frame_for_display(false);
        let [image] = frame.images.as_slice() else {
            panic!("expected a fixed image");
        };
        assert_eq!((image.col, image.row), (2, 1));
        assert_eq!(image.offset, [2, 3]);
        assert_eq!(image.size, [8, 17]);
        assert_eq!(image.layer, ImageLayer::BelowText);
        assert_eq!(image.z, -7);
        assert_eq!(image.source, [0, 0, 1, 1]);
        assert_eq!(&*image.image.rgba, &[10, 20, 30, 255]);
        assert!(frame.next_image_frame.is_none());

        screen.write_output(b"\x1b[3;1H");
        let cursor_moved = screen.frame_for_display(false);
        assert!(Arc::ptr_eq(
            &image.image.rgba,
            &cursor_moved.images[0].image.rgba
        ));

        screen.write_output(b"\x1b[4;1H\r\n");
        let moved = screen.frame_for_display(false);
        assert_eq!(moved.images[0].row, 0);
        assert!(Arc::ptr_eq(&image.image.rgba, &moved.images[0].image.rgba));

        screen.write_output(b"\r\n");
        screen.scroll_fraction = 0.5;
        let preceding = screen.frame_for_display(true);
        assert!(preceding.preceding.is_some());
        assert_eq!(preceding.images[0].row, -1);
        assert!(Arc::ptr_eq(
            &image.image.rgba,
            &preceding.images[0].image.rgba
        ));

        graphics(&mut screen, "a=d,d=I,i=17", &[]);
        assert!(screen.frame_for_display(true).images.is_empty());
        assert_eq!(&*image.image.rgba, &[10, 20, 30, 255]);
    }

    #[test]
    fn animation_updates_owned_image_generation_and_deadline() {
        let mut screen = screen();
        let first = [255, 0, 0, 255];
        let second = [0, 0, 255, 100];
        graphics(&mut screen, "a=T,i=2,f=32,s=1,v=1,C=1", &first);
        graphics(&mut screen, "a=f,i=2,f=32,s=1,v=1,z=40", &second);
        graphics(&mut screen, "a=a,i=2,r=1,z=40,s=3", &[]);

        let now = Instant::now();
        let next = screen.ghostty.tick_image_animation(now).unwrap();
        let before = screen.frame();
        assert_eq!(&*before.images[0].image.rgba, &first);
        assert!(next > now);

        let after_deadline = next + Duration::from_millis(1);
        assert!(screen.ghostty.tick_image_animation(after_deadline).unwrap() > after_deadline);
        let after = screen.frame();
        assert_eq!(&*after.images[0].image.rgba, &second);
        assert_ne!(
            before.images[0].image.generation,
            after.images[0].image.generation
        );
        assert_eq!(&*before.images[0].image.rgba, &first);
    }

    #[test]
    fn changing_only_cell_pixels_updates_image_layout() {
        let mut screen = screen();
        graphics(
            &mut screen,
            "a=T,i=7,f=32,s=1,v=1,c=1,r=1,C=1",
            &[1, 2, 3, 4],
        );
        let old = screen.frame();
        assert_eq!(old.images[0].size, [10, 20]);

        screen.ghostty.set_cell_size(12, 24);
        assert!(screen.ghostty.cell_size_changed());
        screen.ghostty.resize(Size::new(8, 4).unwrap()).unwrap();
        let new = screen.frame();
        assert_eq!(new.images[0].size, [12, 24]);
        assert!(!screen.ghostty.cell_size_changed());
        assert!(Arc::ptr_eq(
            &old.images[0].image.rgba,
            &new.images[0].image.rgba
        ));
    }

    #[test]
    fn synchronized_output_holds_image_pixels_until_release() {
        let mut screen = screen();
        let transmit = "a=T,i=7,f=32,s=1,v=1,C=1";
        graphics(&mut screen, transmit, &[42, 0, 0, 255]);
        let before = screen.frame();
        screen.write_output(b"\x1b[?2026h");
        graphics(&mut screen, transmit, &[0, 42, 0, 255]);

        let held = screen.frame_for_display(false);
        assert!(held.next_image_frame.is_none());
        assert!(Arc::ptr_eq(
            &before.images[0].image.rgba,
            &held.images[0].image.rgba
        ));

        screen.write_output(b"\x1b[?2026l");
        let released = screen.frame();
        assert_eq!(&*released.images[0].image.rgba, &[0, 42, 0, 255]);
        assert_ne!(
            before.images[0].image.generation,
            released.images[0].image.generation
        );
    }
}
