//! Per-cluster bitmap input for Sugarloaf's glyph atlases.
//!
//! Primary glyphs reuse the native FreeType coverage. Only procedural symbols
//! and shaped/fallback/color runs use a small transparent Direct2D glyph tile.
//! This module never creates a window, swap chain or full-frame bitmap.
use crate::{
    grid::{Symbols, rect},
    text::{Font, is_icon},
};
use laztty_core::Cell;
use windows::{
    Win32::{
        Foundation::E_INVALIDARG,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectWrite::*,
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice},
        },
    },
    core::{Interface, Result},
};

/// Straight RGBA8; monochrome glyphs use white RGB and coverage in alpha.
/// `left` and `top` are measured from the terminal cell's top-left corner.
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
    factory: ID2D1Factory1,
    target: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    bitmap: ID2D1Bitmap1,
    size: D2D_SIZE_U,
    symbols: Symbols,
    family: Option<String>,
    points: f32,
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
        if !points.is_finite() || points <= 0. {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let font = Font::new(write.clone(), dpi, family, points, synthetic_bold)?;
            let mut d3d = None;
            let mut create = |driver| {
                D3D11CreateDevice(
                    None,
                    driver,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )
            };
            if create(D3D_DRIVER_TYPE_HARDWARE).is_err() {
                create(D3D_DRIVER_TYPE_WARP)?;
            }
            let dxgi: IDXGIDevice = d3d.expect("successful D3D device creation").cast()?;
            let target = factory
                .CreateDevice(&dxgi)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            target.SetDpi(96., 96.);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let params = write
                .cast::<IDWriteFactory2>()?
                .CreateCustomRenderingParams(
                    1.,
                    0.,
                    0.,
                    0.,
                    DWRITE_PIXEL_GEOMETRY_FLAT,
                    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                    DWRITE_GRID_FIT_MODE_ENABLED,
                )?;
            target.SetTextRenderingParams(&params);
            let brush = target.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.,
                    g: 1.,
                    b: 1.,
                    a: 1.,
                },
                None,
            )?;
            let size = D2D_SIZE_U {
                width: 2 * font.width as u32,
                height: font.height as u32,
            };
            let bitmap = Self::tile(&target, size)?;
            target.SetTarget(&bitmap);
            let symbols = Symbols::new(&factory, font.width, font.height)?;
            Ok(Self {
                font,
                factory,
                target,
                brush,
                bitmap,
                size,
                symbols,
                family: family.map(str::to_owned),
                points,
                #[cfg(test)]
                unclipped_reference: false,
            })
        }
    }

    fn tile(target: &ID2D1DeviceContext, size: D2D_SIZE_U) -> Result<ID2D1Bitmap1> {
        unsafe {
            target.CreateBitmap(
                size,
                None,
                0,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    ..Default::default()
                },
            )
        }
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
        if self.font.dpi == dpi && self.family.as_deref() == family && self.points == points {
            self.font.set_synthetic_bold(synthetic_bold);
            return Ok(());
        }
        let font = Font::new(
            self.font.factory.clone(),
            dpi,
            family,
            points,
            synthetic_bold,
        )?;
        let symbols = Symbols::new(&self.factory, font.width, font.height)?;
        let size = D2D_SIZE_U {
            width: 2 * font.width as u32,
            height: font.height as u32,
        };
        let bitmap = Self::tile(&self.target, size)?;
        unsafe { self.target.SetTarget(&bitmap) };
        self.font = font;
        self.symbols = symbols;
        self.size = size;
        self.bitmap = bitmap;
        self.family = family.map(str::to_owned);
        self.points = points;
        Ok(())
    }

    pub(crate) fn rasterize(&mut self, cell: &Cell) -> Result<Option<GlyphBitmap>> {
        #[cfg(test)]
        if self.unclipped_reference {
            return self.rasterize_options(cell, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
        self.rasterize_options(
            cell,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        )
    }

    fn rasterize_options(
        &mut self,
        cell: &Cell,
        options: D2D1_DRAW_TEXT_OPTIONS,
    ) -> Result<Option<GlyphBitmap>> {
        if cell.wide_spacer || cell.text.is_empty() || cell.text == " " {
            return Ok(None);
        }
        let procedural = self.symbols.handles(&cell.text);
        if !procedural
            && let Some(face) = &mut self.font.glyph_face
            && let Some(mask) = face.rasterize(cell, self.font.synthetic_bold)
        {
            let rgba = mask
                .alpha
                .into_iter()
                .flat_map(|a| [255, 255, 255, a])
                .collect();
            return Ok(Some(GlyphBitmap {
                width: mask.width,
                height: mask.height,
                left: mask.left,
                top: mask.top,
                rgba,
                is_color: false,
            }));
        }
        let span = if cell.wide || is_icon(&cell.text) {
            2
        } else {
            1
        };
        let (w, h) = (self.font.width, self.font.height);
        let reference = !options.contains(D2D1_DRAW_TEXT_OPTIONS_CLIP);
        let (x, y) = if reference { (w, h) } else { (0., 0.) };
        let size = D2D_SIZE_U {
            width: if reference {
                4 * w as u32
            } else {
                2 * w as u32
            },
            height: if reference { 3 * h as u32 } else { h as u32 },
        };
        if self.size != size {
            let bitmap = Self::tile(&self.target, size)?;
            unsafe { self.target.SetTarget(&bitmap) };
            self.bitmap = bitmap;
            self.size = size;
        }
        let bounds = rect(x, y, x + span as f32 * w, y + h);
        let layout = if procedural {
            None
        } else {
            Some(self.font.layout(&cell.text, cell.bold, cell.italic, span)?)
        };
        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F::default()));
            if let Some(layout) = layout {
                layout.draw(&self.target, &self.brush, &bounds, options)
            } else {
                self.symbols
                    .draw(&self.target, &self.brush, &cell.text, x, y, w, h);
            }
            self.target.EndDraw(None, None)?;
        }
        Ok(self.read_tile()?.map(|mut bitmap| {
            bitmap.left -= x as i32;
            bitmap.top -= y as i32;
            bitmap
        }))
    }

    #[cfg(test)]
    pub(crate) fn set_unclipped_reference(&mut self, enabled: bool) {
        self.unclipped_reference = enabled;
    }

    fn read_tile(&self) -> Result<Option<GlyphBitmap>> {
        unsafe {
            let readback = self.target.CreateBitmap(
                self.size,
                None,
                0,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: self.bitmap.GetPixelFormat(),
                    dpiX: 96.,
                    dpiY: 96.,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                },
            )?;
            readback.CopyFromBitmap(None, &self.bitmap, None)?;
            let map = readback.Map(D2D1_MAP_OPTIONS_READ)?;
            let mut bytes = Vec::with_capacity((self.size.width * self.size.height * 4) as usize);
            let (mut min_x, mut min_y) = (self.size.width, self.size.height);
            let (mut max_x, mut max_y) = (0, 0);
            let mut is_color = false;
            for y in 0..self.size.height {
                let row = std::slice::from_raw_parts(
                    map.bits.add((y * map.pitch) as usize),
                    self.size.width as usize * 4,
                );
                for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
                    let a = p[3];
                    if a > 0 {
                        min_x = min_x.min(x as u32);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x as u32 + 1);
                        max_y = max_y.max(y + 1);
                        is_color |= p[..3] != [a, a, a];
                    }
                    let channel = |v: u8| {
                        if a == 0 {
                            0
                        } else {
                            ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
                        }
                    };
                    bytes.extend([channel(p[2]), channel(p[1]), channel(p[0]), a]);
                }
            }
            readback.Unmap()?;
            if min_x >= max_x || min_y >= max_y {
                return Ok(None);
            }
            let width = max_x - min_x;
            let height = max_y - min_y;
            let mut rgba = Vec::with_capacity((width * height * 4) as usize);
            for y in min_y..max_y {
                let start = ((y * self.size.width + min_x) * 4) as usize;
                rgba.extend_from_slice(&bytes[start..start + width as usize * 4]);
            }
            Ok(Some(GlyphBitmap {
                width,
                height,
                left: min_x as i32,
                top: min_y as i32,
                rgba,
                is_color,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_core::Rgb;

    fn cell(text: &str, wide: bool) -> Cell {
        Cell {
            text: text.into(),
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
            wide,
        }
    }

    #[test]
    #[ignore = "offscreen glyph rasterization; requires installed Windows audit font"]
    fn glyph_adapter_samples() -> Result<()> {
        let mut rasterizer = GlyphRasterizer::new(96, Some("UDEV Gothic 35NFLG"), 11., false)?;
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
            ("👩🏽‍💻", true),
            ("1️⃣", true),
        ] {
            let bitmap = rasterizer
                .rasterize(&cell(text, wide))?
                .expect("visible cluster");
            assert_eq!(
                bitmap.rgba.len(),
                (bitmap.width * bitmap.height * 4) as usize
            );
            assert!(bitmap.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
            assert!(bitmap.width <= 2 * w && bitmap.height <= h);
            if text == "👩🏽‍💻" || text == "1️⃣" {
                assert!(bitmap.is_color, "preserve native emoji colors");
            }
            println!(
                "{text:?}: {}x{} at {},{}, color={}",
                bitmap.width, bitmap.height, bitmap.left, bitmap.top, bitmap.is_color
            );
            if text == "\u{e0b9}" {
                let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/measurements/sugarloaf");
                std::fs::create_dir_all(&directory).unwrap();
                let mut tile = vec![0; (w * h * 4) as usize];
                for y in 0..bitmap.height {
                    let start = (((bitmap.top as u32 + y) * w + bitmap.left as u32) * 4) as usize;
                    let source = (y * bitmap.width * 4) as usize;
                    tile[start..start + bitmap.width as usize * 4]
                        .copy_from_slice(&bitmap.rgba[source..source + bitmap.width as usize * 4]);
                }
                std::fs::write(directory.join("e0b9-adapter.rgba"), tile).unwrap();
            }
        }
        Ok(())
    }
}
