//! Rasterize single upright glyphs from the primary face at the grid's physical pixel size.
//! DirectWrite handles runs that need shaping, fallback, color, or fitting beyond the tile.
use freetype::{Face, Library, RenderMode, bitmap::PixelMode, face::LoadFlag};
use laztty_core::Cell;
use std::{ffi::OsString, os::windows::ffi::OsStringExt};
use windows::{Win32::Graphics::DirectWrite::*, core::Interface};

pub(crate) struct RasterMask {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

pub struct GlyphFace {
    face: Face,
    baseline: i32,
    tile: (u32, u32),
}

const MAX_MASK_DIMENSION: u32 = 1024;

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
        if !face.is_scalable()
            || face.has_color()
            || tile.0 > MAX_MASK_DIMENSION
            || tile.1 > MAX_MASK_DIMENSION
        {
            return None;
        }
        face.set_char_size(0, (em * 64.).round() as isize, 72, 72)
            .ok()?;
        Some(Self {
            face,
            baseline,
            tile,
        })
    }

    fn raster_mask(&mut self, ch: char, available: i32, bold: bool) -> Option<RasterMask> {
        let index = self.face.get_char_index(ch as usize)?;
        if self.face.load_glyph(index, LoadFlag::NO_BITMAP).is_err() {
            return None;
        }
        if bold {
            // The face owns the slot until the next glyph load.
            unsafe { freetype::ffi::FT_GlyphSlot_Embolden(self.face.raw_mut().glyph) };
        }
        let slot = self.face.glyph();
        if slot.render_glyph(RenderMode::Normal).is_err() {
            return None;
        }
        let mask = slot.bitmap();
        let (mut width, height) = (mask.width(), mask.rows());
        if width <= 0
            || height <= 0
            || mask.pitch() < width
            || mask.pixel_mode() != Ok(PixelMode::Gray)
        {
            return None;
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
            return None;
        }
        let alpha = pixels
            .chunks_exact(pitch)
            .take(height as usize)
            .flat_map(|row| row[..width as usize].iter().copied())
            .collect();
        Some(RasterMask {
            left,
            top,
            width: width as u32,
            height: height as u32,
            alpha,
        })
    }

    /// The same hinted primary-face coverage used by the Direct2D atlas,
    /// without creating or reading back a GPU bitmap.
    pub(crate) fn rasterize(&mut self, cell: &Cell, synthetic_bold: bool) -> Option<RasterMask> {
        let (ch, width, bold) = self.key(cell, synthetic_bold)?;
        self.raster_mask(ch, width, bold)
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
}
