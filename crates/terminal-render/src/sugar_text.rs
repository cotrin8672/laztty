//! CPU glyph provider for Sugarloaf's persistent terminal atlases.
use crate::{grid, text::Font};
use laztty_core::Cell;
use windows::{Win32::Foundation::E_INVALIDARG, core::Result};

/// Straight RGBA8; monochrome glyphs have white RGB and coverage in alpha.
/// Bearings are measured from the terminal cell's top-left corner.
pub(crate) struct GlyphBitmap {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub rgba: Vec<u8>,
    pub is_color: bool,
}

pub(crate) struct GlyphRasterizer {
    pub(crate) font: Font,
    #[cfg(test)]
    unclipped_reference: bool,
}

impl GlyphRasterizer {
    pub(crate) fn new(
        dpi: u32,
        family: Option<&str>,
        points: f32,
        synthetic_bold: bool,
    ) -> Result<Self> {
        Ok(Self {
            font: Font::new(dpi, family, points, synthetic_bold)?,
            #[cfg(test)]
            unclipped_reference: false,
        })
    }

    pub(crate) fn cell_size(&self) -> (u32, u32) {
        (self.font.width as u32, self.font.height as u32)
    }

    pub(crate) fn reconfigure(
        &mut self,
        dpi: u32,
        family: Option<&str>,
        points: f32,
        synthetic_bold: bool,
    ) -> Result<()> {
        if !points.is_finite() || points <= 0. {
            return Err(E_INVALIDARG.into());
        }
        if self.font.family() != family {
            self.font = Font::new(dpi, family, points, synthetic_bold)?;
        } else {
            self.font.reconfigure(dpi, points)?;
            self.font.set_synthetic_bold(synthetic_bold);
        }
        Ok(())
    }

    pub(crate) fn rasterize(&mut self, cell: &Cell) -> Result<Option<GlyphBitmap>> {
        if cell.wide_spacer || cell.text.is_empty() || cell.text == " " {
            return Ok(None);
        }
        let (width, height) = self.cell_size();
        if let Some(sprite) = grid::rasterize(&cell.text, width, height) {
            return Ok(Some(sprite));
        }
        #[cfg(test)]
        let unclipped = self.unclipped_reference;
        #[cfg(not(test))]
        let unclipped = false;
        self.font.rasterize(cell, unclipped)
    }

    pub(crate) fn rasterize_run(&mut self, cells: &[Cell]) -> Result<Option<GlyphBitmap>> {
        self.font.rasterize_run(cells)
    }

    #[cfg(test)]
    pub(crate) fn run_glyph_ids(&mut self, cells: &[Cell]) -> Result<Vec<u16>> {
        self.font.run_glyph_ids(cells)
    }

    #[cfg(test)]
    pub(crate) fn set_unclipped_reference(&mut self, enabled: bool) {
        self.unclipped_reference = enabled;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_core::Rgb;

    fn cell(text: &str, wide: bool) -> Cell {
        Cell {
            text: text.into(),
            wide,
            fg: Rgb {
                r: 255,
                g: 255,
                b: 255,
            },
            bg: Rgb { r: 0, g: 0, b: 0 },
            default_background: true,
            italic: false,
            bold: false,
            underline: None,
            strikeout: false,
            wide_spacer: false,
        }
    }

    #[test]
    #[ignore = "offscreen glyph rasterization; requires installed Windows audit font"]
    fn glyph_adapter_samples() -> Result<()> {
        let mut rasterizer = GlyphRasterizer::new(96, Some("UDEV Gothic 35NFLG"), 11., true)?;
        let (w, h) = rasterizer.cell_size();
        assert_eq!((w, h), (9, 18));
        for (text, wide) in [
            ("A", false),
            ("/", false),
            ("\\", false),
            ("日", true),
            ("x\u{301}", false),
            ("か\u{3099}", true),
            ("\u{e0b9}", false),
            ("\u{e0bc}", false),
            ("╭", false),
            ("\u{f0670}", false),
            ("👩🏽‍💻", true),
            ("1️⃣", true),
        ] {
            for bold in [false, true] {
                let mut cell = cell(text, wide);
                cell.bold = bold;
                let bitmap = rasterizer.rasterize(&cell)?.expect("visible cluster");
                assert_eq!(
                    bitmap.rgba.len(),
                    (bitmap.width * bitmap.height * 4) as usize
                );
                assert!(bitmap.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
                assert!(bitmap.left >= 0 && bitmap.top >= 0);
                assert!(
                    bitmap.left as u32 + bitmap.width <= 2 * w
                        && bitmap.top as u32 + bitmap.height <= h
                );
                assert_eq!(
                    rasterizer.font.missing_glyphs(&cell)?,
                    0,
                    "provider .notdef for {text:?}"
                );
                if text == "👩🏽‍💻" || text == "1️⃣" {
                    assert!(bitmap.is_color, "preserve color emoji cluster");
                }
                println!(
                    "{text:?} bold={bold}: {}x{} at {},{}, color={}, coverage={}",
                    bitmap.width,
                    bitmap.height,
                    bitmap.left,
                    bitmap.top,
                    bitmap.is_color,
                    bitmap
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| u64::from(p[3]))
                        .sum::<u64>()
                );
                let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/measurements/font-migration-pixels");
                std::fs::create_dir_all(&directory).unwrap();
                let mut tile = vec![0; (2 * w * h * 4) as usize];
                for y in 0..bitmap.height {
                    let start =
                        (((bitmap.top as u32 + y) * 2 * w + bitmap.left as u32) * 4) as usize;
                    let source = (y * bitmap.width * 4) as usize;
                    tile[start..start + bitmap.width as usize * 4]
                        .copy_from_slice(&bitmap.rgba[source..source + bitmap.width as usize * 4]);
                }
                let name = text
                    .chars()
                    .map(|c| format!("{:X}", c as u32))
                    .collect::<Vec<_>>()
                    .join("-");
                std::fs::write(directory.join(format!("{name}-{bold}.rgba")), tile).unwrap();
                if text == "\u{e0b9}" && !bold {
                    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../target/measurements/sugarloaf");
                    std::fs::create_dir_all(&directory).unwrap();
                    let mut tile = vec![0; (w * h * 4) as usize];
                    for y in 0..bitmap.height {
                        let start =
                            (((bitmap.top as u32 + y) * w + bitmap.left as u32) * 4) as usize;
                        let source = (y * bitmap.width * 4) as usize;
                        tile[start..start + bitmap.width as usize * 4].copy_from_slice(
                            &bitmap.rgba[source..source + bitmap.width as usize * 4],
                        );
                    }
                    std::fs::write(directory.join("e0b9-adapter.rgba"), tile).unwrap();
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "offscreen rasterization; requires installed UDEV audit font"]
    fn synthetic_bold_preserves_disconnected_contours() -> Result<()> {
        let mut rasterizer = GlyphRasterizer::new(96, Some("UDEV Gothic 35NFLG"), 11., true)?;
        for text in ["i", "示", "索", "除", "が"] {
            let mut sample = cell(text, text != "i");
            let normal = rasterizer.rasterize(&sample)?.unwrap();
            sample.bold = true;
            let bold = rasterizer.rasterize(&sample)?.unwrap();
            let coverage = |bitmap: &GlyphBitmap| {
                bitmap
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u64::from(p[3]))
                    .sum::<u64>()
            };
            assert!(
                coverage(&bold) > coverage(&normal),
                "synthetic bold thinned {text}"
            );
        }
        Ok(())
    }
}
