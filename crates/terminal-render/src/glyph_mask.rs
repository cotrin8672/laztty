//! Rasterize single upright glyphs from the primary face at the grid's physical pixel size.
//! DirectWrite handles runs that need shaping, fallback, color, or fitting beyond the tile.
use crate::grid::rect;
use freetype::{Face, Library, RenderMode, bitmap::PixelMode, face::LoadFlag};
use laztty_core::Cell;
use std::{collections::HashMap, ffi::OsString, os::windows::ffi::OsStringExt};
use windows::{
    Win32::Graphics::{
        Direct2D::{Common::*, *},
        DirectWrite::*,
        Dxgi::Common::DXGI_FORMAT_A8_UNORM,
    },
    core::{Interface, Result},
};

struct Mask {
    source: D2D_RECT_F,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

pub struct GlyphFace {
    face: Face,
    baseline: i32,
    tile: (u32, u32),
    atlas: Option<ID2D1Bitmap>,
    masks: HashMap<(char, i32, bool), Option<Mask>>,
}

const ATLAS_SIZE: u32 = 1024;

impl GlyphFace {
    pub fn open(
        primary: &IDWriteFont,
        em: f32,
        baseline: i32,
        width: f32,
        height: f32,
    ) -> Option<Self> {
        // Use DirectWrite's chosen file and collection index, including per-user fonts.
        let (path, index) = unsafe {
            let face = primary.CreateFontFace().ok()?;
            let mut count = 0;
            face.GetFiles(&mut count, None).ok()?;
            if count != 1 || face.GetSimulations() != DWRITE_FONT_SIMULATIONS_NONE {
                return None;
            }
            let mut file = None;
            face.GetFiles(&mut count, Some(&mut file)).ok()?;
            let file = file?;
            let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
            let mut key = std::ptr::null_mut();
            let mut size = 0;
            file.GetReferenceKey(&mut key, &mut size).ok()?;
            let len = loader.GetFilePathLengthFromKey(key, size).ok()? as usize;
            let mut path = vec![0; len + 1];
            loader.GetFilePathFromKey(key, size, &mut path).ok()?;
            (OsString::from_wide(&path[..len]), face.GetIndex())
        };
        let library = Library::init().ok()?;
        let face = library.new_face(&path, index as isize).ok().or_else(|| {
            library
                .new_memory_face(std::fs::read(&path).ok()?, index as isize)
                .ok()
        })?;
        let tile = (2 * width as u32, height as u32);
        if !face.is_scalable() || face.has_color() || tile.0 > ATLAS_SIZE || tile.1 > ATLAS_SIZE {
            return None;
        }
        face.set_char_size(0, (em * 64.).round() as isize, 72, 72)
            .ok()?;
        Some(Self {
            face,
            baseline,
            tile,
            atlas: None,
            masks: HashMap::new(),
        })
    }

    fn mask(
        &mut self,
        target: &ID2D1RenderTarget,
        ch: char,
        available: i32,
        bold: bool,
    ) -> Result<Option<Mask>> {
        let Some(index) = self.face.get_char_index(ch as usize) else {
            return Ok(None);
        };
        if self.face.load_glyph(index, LoadFlag::NO_BITMAP).is_err() {
            return Ok(None);
        }
        if bold {
            // The face owns the slot until the next glyph load.
            unsafe { freetype::ffi::FT_GlyphSlot_Embolden(self.face.raw_mut().glyph) };
        }
        let slot = self.face.glyph();
        if slot.render_glyph(RenderMode::Normal).is_err() {
            return Ok(None);
        }
        let mask = slot.bitmap();
        let (mut width, height) = (mask.width(), mask.rows());
        if width <= 0
            || height <= 0
            || mask.pitch() < width
            || mask.pixel_mode() != Ok(PixelMode::Gray)
        {
            return Ok(None);
        }
        let left = slot.bitmap_left();
        let top = self.baseline - slot.bitmap_top();
        let mut pitch = mask.pitch() as usize;
        let mut pixels = mask.buffer();
        let mut fitted = Vec::new();
        // A hinted stem may leave just its antialiasing fringe in the next column.
        // Fold that coverage into the edge pixel without moving the rest of the glyph.
        if left >= 0
            && width > 1
            && left + width == available + 1
            && pixels
                .chunks_exact(pitch)
                .all(|row| row[width as usize - 1] < u8::MAX)
        {
            width -= 1;
            for row in pixels.chunks_exact(pitch) {
                let (body, fringe) = row.split_at(width as usize);
                fitted.extend_from_slice(&body[..body.len() - 1]);
                fitted.push(body[body.len() - 1].saturating_add(fringe[0]));
            }
            pixels = &fitted;
            pitch = width as usize;
        }
        if left < 0 || top < 0 || left + width > available || top + height > self.tile.1 as i32 {
            return Ok(None);
        }
        let atlas = if let Some(atlas) = &self.atlas {
            atlas
        } else {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.,
                dpiY: 96.,
            };
            let bitmap = unsafe {
                target.CreateBitmap(
                    D2D_SIZE_U {
                        width: ATLAS_SIZE,
                        height: ATLAS_SIZE,
                    },
                    None,
                    0,
                    &props,
                )?
            };
            self.atlas.insert(bitmap)
        };
        let slot_index = self.masks.len() as u32;
        let columns = ATLAS_SIZE / self.tile.0;
        let x = slot_index % columns * self.tile.0;
        let y = slot_index / columns * self.tile.1;
        let region = D2D_RECT_U {
            left: x,
            top: y,
            right: x + width as u32,
            bottom: y + height as u32,
        };
        unsafe { atlas.CopyFromMemory(Some(&region), pixels.as_ptr().cast(), pitch as u32)? };
        Ok(Some(Mask {
            source: rect(
                x as f32,
                y as f32,
                region.right as f32,
                region.bottom as f32,
            ),
            left,
            top,
            width,
            height,
        }))
    }

    fn key(&self, cell: &Cell, synthetic_bold: bool) -> Option<(char, i32, bool)> {
        if cell.italic || (cell.bold && !synthetic_bold) || cell.wide_spacer {
            return None;
        }
        let mut chars = cell.text.chars();
        let ch = chars.next()?;
        if ch == ' ' || chars.next().is_some() {
            return None;
        }
        let width = if cell.wide || crate::text::is_icon(&cell.text) {
            self.tile.0
        } else if ch.is_ascii() {
            self.tile.0 / 2
        } else {
            return None;
        };
        Some((ch, width as i32, cell.bold))
    }

    fn cache(&mut self, target: &ID2D1RenderTarget, key: (char, i32, bool)) -> Result<()> {
        if !self.masks.contains_key(&key) {
            let capacity = (ATLAS_SIZE / self.tile.0) * (ATLAS_SIZE / self.tile.1);
            if self.masks.len() >= capacity as usize {
                self.discard_bitmaps();
            }
            let (ch, width, bold) = key;
            let mask = self.mask(target, ch, width, bold)?;
            self.masks.insert(key, mask);
        }
        Ok(())
    }

    // Updating an atlas already referenced by pending drawing commands can flush the batch.
    pub fn prepare<'a>(
        &mut self,
        target: &ID2D1RenderTarget,
        cells: impl Iterator<Item = &'a Cell>,
        synthetic_bold: bool,
    ) -> Result<()> {
        for cell in cells {
            if let Some(key) = self.key(cell, synthetic_bold) {
                self.cache(target, key)?;
            }
        }
        Ok(())
    }

    pub fn draw(
        &mut self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        cell: &Cell,
        bounds: &D2D_RECT_F,
        synthetic_bold: bool,
    ) -> Result<bool> {
        let Some(key) = self.key(cell, synthetic_bold) else {
            return Ok(false);
        };
        // A frame with more distinct glyphs than slots can roll the atlas during preparation.
        let cached = match self.masks.get(&key) {
            Some(cached) => cached,
            None => {
                self.cache(target, key)?;
                &self.masks[&key]
            }
        };
        let Some(mask) = cached else {
            return Ok(false);
        };
        let left = bounds.left + mask.left as f32;
        let top = bounds.top + mask.top as f32;
        let dest = rect(
            left,
            top,
            left + mask.width as f32,
            top + mask.height as f32,
        );
        unsafe {
            let mode = target.GetAntialiasMode();
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            target.FillOpacityMask(
                self.atlas.as_ref().expect("a cached mask has an atlas"),
                brush,
                D2D1_OPACITY_MASK_CONTENT_GRAPHICS,
                Some(&dest),
                Some(&mask.source),
            );
            target.SetAntialiasMode(mode);
        }
        Ok(true)
    }

    pub fn discard_bitmaps(&mut self) {
        self.masks.clear();
        self.atlas = None;
    }
}
