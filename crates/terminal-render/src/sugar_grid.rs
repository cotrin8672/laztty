//! Persistent Sugarloaf GPU grids fed by cached, per-cluster font masks.
use crate::{
    GridPlacement, ligatures,
    sugar_text::{GlyphBitmap, GlyphRasterizer},
};
use bytemuck::Zeroable;
use laztty_core::{Cell, Cursor, CursorShape, Rgb, UnderlineStyle};
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
};
use sugarloaf::grid::{
    AtlasSlot, CellBg, CellText, GlyphKey, GridUniforms, RasterizedGlyph, webgpu::WgpuGridRenderer,
};
use windows::{
    Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY},
    core::{Error, Result},
};

const CACHE_LIMIT: usize = 8192;

#[derive(Clone, Copy)]
pub(crate) struct GridCursor {
    pub cursor: Cursor,
    pub foreground: Rgb,
    pub background: Rgb,
    pub border: Rgb,
    pub focused: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct GridCursors<'a> {
    pub active: Option<GridCursor>,
    pub active_position: Option<[f32; 2]>,
    pub inactive: &'a [(Cursor, Rgb)],
    pub caret: Option<(u16, u16)>,
    pub selection: &'a [std::ops::RangeInclusive<usize>],
    pub pane: Option<GridPane<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct GridPane<'a> {
    pub focus: &'a crate::PaneFocus,
    pub opacity: f32,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum MaskKind {
    Underline(u8),
    Strikeout,
    Outline,
    Beam,
    CursorUnderline,
}

#[derive(Hash, PartialEq, Eq)]
enum CacheKey {
    Text(String, bool, bool, bool),
    Run(String, bool, bool, u16),
    Mask(MaskKind, u32, u32),
}

#[derive(Clone, Copy)]
struct CachedGlyph {
    slot: AtlasSlot,
    atlas: u8,
}

impl CachedGlyph {
    fn at(self, col: u16, row: u16, color: Rgb) -> CellText {
        CellText {
            glyph_pos: [self.slot.x.into(), self.slot.y.into()],
            glyph_size: [self.slot.w.into(), self.slot.h.into()],
            bearings: [self.slot.bearing_x, self.slot.bearing_y],
            grid_pos: [col, row],
            color: [color.r, color.g, color.b, 255],
            atlas: self.atlas,
            page: self.slot.page,
            bools: CellText::BOOL_NO_MIN_CONTRAST,
            ..Default::default()
        }
    }
}

enum BuildError {
    Raster(Error),
    AtlasFull,
}

impl From<Error> for BuildError {
    fn from(error: Error) -> Self {
        Self::Raster(error)
    }
}

pub(crate) struct SugarGrid {
    gpu: WgpuGridRenderer,
    size: (u16, u16),
    cache: HashMap<CacheKey, Option<CachedGlyph>>,
    next_glyph: u32,
    row_hashes: Vec<Option<u64>>,
    uniforms: GridUniforms,
    pane_mode: bool,
    viewport: (u32, u32),
}

impl SugarGrid {
    #[cfg(test)]
    pub(crate) fn cache_state(&self) -> (usize, u32) {
        (self.cache.len(), self.next_glyph)
    }

    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            gpu: WgpuGridRenderer::new_from_device(device, queue, format, 1, 1),
            size: (1, 1),
            cache: HashMap::new(),
            next_glyph: 1,
            row_hashes: vec![None],
            uniforms: GridUniforms::zeroed(),
            pane_mode: false,
            viewport: (1, 1),
        }
    }

    pub(crate) fn clear_cache(&mut self) {
        self.gpu.clear_atlas();
        self.cache.clear();
        self.row_hashes.fill(None);
        self.next_glyph = 1;
    }

    pub(crate) fn prepare(
        &mut self,
        raster: &mut GlyphRasterizer,
        cells: &[Cell],
        cols: u16,
        rows: u16,
        placement: GridPlacement,
        mut cursors: GridCursors<'_>,
    ) -> Result<()> {
        if cols == 0 || rows == 0 || cells.len() < usize::from(cols) * usize::from(rows) {
            return Err(E_INVALIDARG.into());
        }
        if self.size != (cols, rows) {
            self.gpu.resize(cols.into(), rows.into());
            self.size = (cols, rows);
            self.row_hashes = vec![None; usize::from(rows)];
        }
        if self.cache.len() >= CACHE_LIMIT {
            self.clear_cache();
        }
        let (cw, ch) = raster.cell_size();
        let (width, height) = placement.viewport;
        self.viewport = placement.viewport;
        if cw == 0 || ch == 0 || width == 0 || height == 0 {
            return Err(E_INVALIDARG.into());
        }
        if self.pane_mode != cursors.pane.is_some() {
            self.row_hashes.fill(None);
            self.pane_mode = cursors.pane.is_some();
        }
        self.uniforms = GridUniforms {
            projection: [
                2. / width as f32,
                0.,
                0.,
                0.,
                0.,
                -2. / height as f32,
                0.,
                0.,
                0.,
                0.,
                1.,
                0.,
                -1.,
                1.,
                0.,
                1.,
            ],
            grid_padding: [placement.origin.1 as f32, 0., 0., placement.origin.0 as f32],
            cell_size: [cw as f32, ch as f32],
            grid_size: [cols.into(), rows.into()],
            cursor_pos: [u32::MAX; 2],
            ..GridUniforms::zeroed()
        };
        if let Some(pane) = cursors.pane {
            self.uniforms.flags |= GridUniforms::FLAG_PANE_EFFECT;
            self.uniforms.pane_rect = pane.focus.active.map(u32::from);
            self.uniforms.pane_opacity[0] = pane.opacity;
        }
        cursors.active = cursors
            .active
            .filter(|c| c.cursor.col < cols && c.cursor.row < rows);
        cursors.active_position = cursors
            .active
            .filter(|c| c.focused)
            .and(cursors.active_position);
        // Atlas eviction invalidates every row's instances. Rebuild the complete
        // visible grid once; an individually oversized frame returns an error.
        for attempt in 0..2 {
            match self.prepare_rows(raster, cells, cursors) {
                Ok(()) => return Ok(()),
                Err(BuildError::Raster(error)) => return Err(error),
                Err(BuildError::AtlasFull) if attempt == 0 => self.clear_cache(),
                Err(BuildError::AtlasFull) => {
                    return Err(Error::new(
                        E_OUTOFMEMORY,
                        "Sugarloaf visible glyph atlas is full",
                    ));
                }
            }
        }
        unreachable!()
    }

    pub(crate) fn draw(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw_background(pass);
        self.draw_text(pass, None);
    }

    pub(crate) fn draw_background(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        if self.pane_mode {
            let placement = GridPlacement {
                viewport: self.viewport,
                origin: (
                    self.uniforms.grid_padding[3] as i32,
                    self.uniforms.grid_padding[0] as i32,
                ),
            };
            let cell_size = (
                self.uniforms.cell_size[0] as u32,
                self.uniforms.cell_size[1] as u32,
            );
            if let Some([x, y, width, height]) = placement.clip_grid(self.size, cell_size) {
                pass.set_scissor_rect(x, y, width, height);
                self.gpu.render_bg(pass, &self.uniforms);
            }
        } else {
            self.set_clip(pass, None);
            self.gpu.render_bg(pass, &self.uniforms);
        }
    }

    pub(crate) fn draw_background_over(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
    ) {
        self.set_clip(pass, clip);
        self.gpu.render_bg_over(pass, &self.uniforms);
    }

    pub(crate) fn draw_text(&mut self, pass: &mut wgpu::RenderPass<'_>, clip: Option<[u32; 4]>) {
        self.set_clip(pass, clip);
        self.gpu.render_text(pass, &self.uniforms);
    }

    fn set_clip(&self, pass: &mut wgpu::RenderPass<'_>, clip: Option<[u32; 4]>) {
        let [x, y, width, height] = clip.unwrap_or([0, 0, self.viewport.0, self.viewport.1]);
        pass.set_scissor_rect(x, y, width, height);
    }

    fn prepare_rows(
        &mut self,
        raster: &mut GlyphRasterizer,
        cells: &[Cell],
        cursors: GridCursors<'_>,
    ) -> std::result::Result<(), BuildError> {
        let (cols, rows) = self.size;
        let (cw, ch) = raster.cell_size();
        for row in 0..rows {
            let start = usize::from(row) * usize::from(cols);
            let row_cells = &cells[start..start + usize::from(cols)];
            let row_cursor = cursors
                .active
                .filter(|c| cursors.active_position.is_none() && c.cursor.row == row);
            let boundaries = ligatures::row_boundaries(
                cols,
                row,
                cursors.caret.or_else(|| {
                    cursors
                        .active
                        .map(|cursor| (cursor.cursor.col, cursor.cursor.row))
                }),
                cursors.selection,
                cursors.inactive,
            );
            let hash = hash_row(row_cells, row_cursor, &boundaries);
            let hash = if let Some(pane) = cursors.pane {
                let mut state = DefaultHasher::new();
                hash.hash(&mut state);
                let separators = &pane.focus.dividers;
                let from = separators.partition_point(|index| *index < start);
                let to = separators.partition_point(|index| *index < start + usize::from(cols));
                separators[from..to].hash(&mut state);
                state.finish()
            } else {
                hash
            };
            if self.row_hashes[usize::from(row)] == Some(hash) {
                continue;
            }
            let mut backgrounds = Vec::with_capacity(usize::from(cols));
            let mut glyphs = Vec::new();
            let mut text_glyphs = Vec::new();
            let mut strikeouts = Vec::new();
            let block = row_cursor.filter(|c| c.focused && c.cursor.shape == CursorShape::Block);
            let cursor_span = block
                .and_then(|c| row_cells.get(usize::from(c.cursor.col)))
                .map_or(0, |cell| 1 + u16::from(cell.wide));
            let mut runs = Vec::new();
            for range in ligatures::candidates(row_cells, &boundaries, cw) {
                if let Some(glyph) = self.run_glyph(raster, &row_cells[range.clone()])? {
                    runs.push((range, glyph));
                }
            }
            let mut runs = runs.into_iter().peekable();
            let mut joined_until = 0;
            for (col, cell) in row_cells.iter().enumerate() {
                let col = col as u16;
                let selected = block.filter(|c| {
                    col >= c.cursor.col && col < c.cursor.col.saturating_add(cursor_span)
                });
                let bg = selected
                    .map(|c| c.background)
                    .or_else(|| (!cell.default_background).then_some(cell.bg));
                let divider = cursors.pane.is_some_and(|pane| {
                    pane.focus
                        .dividers
                        .binary_search(&(start + usize::from(col)))
                        .is_ok()
                });
                backgrounds.push(if self.pane_mode && bg.is_none() {
                    CellBg {
                        rgba: [cell.bg.r, cell.bg.g, cell.bg.b, u8::from(divider)],
                    }
                } else {
                    bg.map_or(CellBg::TRANSPARENT, |rgb| CellBg {
                        rgba: [rgb.r, rgb.g, rgb.b, 255],
                    })
                });
                let foreground = selected.map_or(cell.fg, |c| c.foreground);
                let span = 1 + u32::from(cell.wide);
                if runs
                    .peek()
                    .is_some_and(|(range, _)| range.start == usize::from(col))
                {
                    let (range, glyph) = runs.next().unwrap();
                    joined_until = range.end;
                    text_glyphs.push(glyph.at(col, row, foreground));
                }
                if let Some(line) = cell.underline.filter(|_| !cell.wide_spacer) {
                    let decoration = self.mask(MaskKind::Underline(line.style as u8), cw, ch)?;
                    for offset in 0..span {
                        if u32::from(col) + offset < u32::from(cols) {
                            glyphs.push(decoration.at(
                                col + offset as u16,
                                row,
                                line.color.unwrap_or(foreground),
                            ));
                        }
                    }
                }
                if !cell.wide_spacer
                    && usize::from(col) >= joined_until
                    && !cell.text.is_empty()
                    && cell.text != " "
                    && let Some(glyph) = self.glyph(raster, cell)?
                {
                    text_glyphs.push(glyph.at(col, row, foreground));
                }
                if cell.strikeout {
                    let decoration = self.mask(MaskKind::Strikeout, cw * span, ch)?;
                    strikeouts.push(decoration.at(col, row, foreground));
                }
            }
            glyphs.extend(text_glyphs);
            glyphs.extend(strikeouts);
            if let Some(pane) = cursors.pane {
                for glyph in &mut glyphs {
                    let index =
                        usize::from(row) * usize::from(cols) + usize::from(glyph.grid_pos[0]);
                    if pane.focus.dividers.binary_search(&index).is_ok() {
                        glyph.bools |= CellText::BOOL_PANE_DIVIDER;
                    }
                }
            }
            self.gpu.write_row(row.into(), &backgrounds, &glyphs);
            self.row_hashes[usize::from(row)] = Some(hash);
        }
        let mut overlay = Vec::new();
        if let Some(cursor) = cursors.active {
            let cell = &cells[usize::from(cursor.cursor.row) * usize::from(cols)
                + usize::from(cursor.cursor.col)];
            let width = cw * (1 + u32::from(cell.wide));
            let (col, row, flags) = if let Some([x, y]) = cursors.active_position {
                self.uniforms.pixel_cursor = [x, y, width as f32, ch as f32];
                if cursor.cursor.shape == CursorShape::Block {
                    let rgba = |color: Rgb| {
                        [color.r, color.g, color.b, 255].map(|channel| f32::from(channel) / 255.)
                    };
                    self.uniforms.cursor_color = rgba(cursor.foreground);
                    self.uniforms.cursor_bg_color = rgba(cursor.background);
                }
                // The atlas instance stays fixed while the uniform moves it each frame.
                (
                    0,
                    0,
                    CellText::BOOL_PIXEL_CURSOR | CellText::BOOL_IS_CURSOR_GLYPH,
                )
            } else {
                (cursor.cursor.col, cursor.cursor.row, 0)
            };
            let mut add = |kind| -> std::result::Result<(), BuildError> {
                let mask = self.mask(kind, width, ch)?;
                let mut glyph = mask.at(col, row, cursor.border);
                glyph.bools |= flags;
                overlay.push(glyph);
                Ok(())
            };
            if !cursor.focused
                || (cursor.cursor.shape == CursorShape::Block && cursor.border != cursor.background)
            {
                add(MaskKind::Outline)?;
            }
            if cursor.focused {
                match cursor.cursor.shape {
                    CursorShape::Block => (),
                    CursorShape::Beam => add(MaskKind::Beam)?,
                    CursorShape::Underline => add(MaskKind::CursorUnderline)?,
                }
            }
        }
        for &(cursor, border) in cursors.inactive {
            if cursor.col >= cols || cursor.row >= rows {
                continue;
            }
            let cell =
                &cells[usize::from(cursor.row) * usize::from(cols) + usize::from(cursor.col)];
            let width = cw * (1 + u32::from(cell.wide));
            let outline = self.mask(MaskKind::Outline, width, ch)?;
            overlay.push(outline.at(cursor.col, cursor.row, border));
        }
        self.gpu.set_cursor(&[], &overlay);
        Ok(())
    }

    fn glyph(
        &mut self,
        raster: &mut GlyphRasterizer,
        cell: &Cell,
    ) -> std::result::Result<Option<CachedGlyph>, BuildError> {
        let key = CacheKey::Text(cell.text.clone(), cell.bold, cell.italic, cell.wide);
        if let Some(glyph) = self.cache.get(&key) {
            return Ok(*glyph);
        }
        let Some(bitmap) = raster.rasterize(cell)? else {
            self.cache.insert(key, None);
            return Ok(None);
        };
        self.cache_bitmap(key, bitmap)
    }

    fn run_glyph(
        &mut self,
        raster: &mut GlyphRasterizer,
        cells: &[Cell],
    ) -> std::result::Result<Option<CachedGlyph>, BuildError> {
        let text = cells.iter().map(|cell| cell.text.as_str()).collect();
        let key = CacheKey::Run(text, cells[0].bold, cells[0].italic, cells.len() as u16);
        if let Some(glyph) = self.cache.get(&key) {
            return Ok(*glyph);
        }
        let Some(bitmap) = raster.rasterize_run(cells)? else {
            self.cache.insert(key, None);
            return Ok(None);
        };
        self.cache_bitmap(key, bitmap)
    }

    fn cache_bitmap(
        &mut self,
        key: CacheKey,
        bitmap: GlyphBitmap,
    ) -> std::result::Result<Option<CachedGlyph>, BuildError> {
        let pixels = if bitmap.is_color {
            let mut pixels = bitmap.rgba;
            for pixel in pixels.as_chunks_mut::<4>().0 {
                for channel in 0..3 {
                    pixel[channel] =
                        ((u16::from(pixel[channel]) * u16::from(pixel[3]) + 127) / 255) as u8;
                }
            }
            pixels
        } else {
            bitmap
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3])
                .collect()
        };
        let glyph = self.insert_bitmap(
            bitmap.width,
            bitmap.height,
            bitmap.left,
            bitmap.top,
            bitmap.is_color,
            &pixels,
        )?;
        self.cache.insert(key, Some(glyph));
        Ok(Some(glyph))
    }

    fn mask(
        &mut self,
        kind: MaskKind,
        width: u32,
        height: u32,
    ) -> std::result::Result<CachedGlyph, BuildError> {
        let key = CacheKey::Mask(kind, width, height);
        if let Some(Some(glyph)) = self.cache.get(&key) {
            return Ok(*glyph);
        }
        let pixels = decoration_mask(kind, width, height);
        let glyph = self.insert_bitmap(width, height, 0, 0, false, &pixels)?;
        self.cache.insert(key, Some(glyph));
        Ok(glyph)
    }

    fn insert_bitmap(
        &mut self,
        width: u32,
        height: u32,
        left: i32,
        top: i32,
        color: bool,
        pixels: &[u8],
    ) -> std::result::Result<CachedGlyph, BuildError> {
        let dimension =
            |value| u16::try_from(value).map_err(|_| BuildError::Raster(E_INVALIDARG.into()));
        let bearing =
            |value| i16::try_from(value).map_err(|_| BuildError::Raster(E_INVALIDARG.into()));
        let raster = RasterizedGlyph {
            width: dimension(width)?,
            height: dimension(height)?,
            bearing_x: bearing(left)?,
            bearing_y: bearing(self.uniforms.cell_size[1] as i32 - top)?,
            bytes: pixels,
        };
        let key = GlyphKey {
            font_id: 0,
            glyph_id: self.next_glyph,
            size_bucket: 0,
        };
        let slot = if color {
            self.gpu.insert_glyph_color(key, raster)
        } else {
            self.gpu.insert_glyph(key, raster)
        };
        self.next_glyph = self.next_glyph.wrapping_add(1);
        Ok(CachedGlyph {
            slot: slot.ok_or(BuildError::AtlasFull)?,
            atlas: if color {
                CellText::ATLAS_COLOR
            } else {
                CellText::ATLAS_GRAYSCALE
            },
        })
    }
}

fn hash_row(cells: &[Cell], cursor: Option<GridCursor>, boundaries: &[u8]) -> u64 {
    let mut hash = DefaultHasher::new();
    boundaries.hash(&mut hash);
    for cell in cells {
        cell.text.hash(&mut hash);
        [
            cell.fg.r, cell.fg.g, cell.fg.b, cell.bg.r, cell.bg.g, cell.bg.b,
        ]
        .hash(&mut hash);
        (
            cell.default_background,
            cell.bold,
            cell.italic,
            cell.strikeout,
            cell.wide,
            cell.wide_spacer,
        )
            .hash(&mut hash);
        cell.underline
            .map(|line| (line.style as u8, line.color.map(|c| [c.r, c.g, c.b])))
            .hash(&mut hash);
    }
    cursor
        .map(|c| {
            (
                c.cursor.col,
                c.cursor.shape as u8,
                c.focused,
                [
                    c.foreground.r,
                    c.foreground.g,
                    c.foreground.b,
                    c.background.r,
                    c.background.g,
                    c.background.b,
                    c.border.r,
                    c.border.g,
                    c.border.b,
                ],
            )
        })
        .hash(&mut hash);
    hash.finish()
}

fn decoration_mask(kind: MaskKind, width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![0; (width * height) as usize];
    let mut fill = |left: f32, top: f32, right: f32, bottom: f32| {
        for y in top.max(0.).floor() as u32..bottom.min(height as f32).ceil().max(0.) as u32 {
            for x in left.max(0.).floor() as u32..right.min(width as f32).ceil().max(0.) as u32 {
                let coverage = (right.min(x as f32 + 1.) - left.max(x as f32)).clamp(0., 1.)
                    * (bottom.min(y as f32 + 1.) - top.max(y as f32)).clamp(0., 1.);
                let pixel = &mut pixels[(y * width + x) as usize];
                *pixel = (*pixel).max((coverage * 255.).round() as u8);
            }
        }
    };
    let w = width as f32;
    let h = height as f32;
    match kind {
        MaskKind::Underline(style) => {
            let stroke = (h / 18.).round().max(1.);
            let mut line =
                |x: f32, width: f32, lift: f32| fill(x, h - lift - stroke, x + width, h - lift);
            if style == UnderlineStyle::Double as u8 {
                line(0., w, 0.);
                line(0., w, 2. * stroke);
            } else if style == UnderlineStyle::Curly as u8 {
                for x in 0..width {
                    let phase = std::f32::consts::TAU * x as f32 / w;
                    line(x as f32, 1., phase.sin().max(0.) * stroke);
                }
            } else if style == UnderlineStyle::Dotted as u8 || style == UnderlineStyle::Dashed as u8
            {
                let parts = if style == UnderlineStyle::Dotted as u8 {
                    4.
                } else {
                    2.
                };
                let length = (w / parts).floor().max(1.);
                let mut x = 0.;
                while x < w {
                    line(x, length.min(w - x), 0.);
                    x += length * 2.;
                }
            } else {
                line(0., w, 0.);
            }
        }
        MaskKind::Strikeout => fill(0., (h / 2.).floor(), w, (h / 2.).floor() + 1.),
        MaskKind::Outline => {
            fill(0., 0., w, 1.);
            fill(0., h - 1., w, h);
            fill(0., 0., 1., h);
            fill(w - 1., 0., w, h);
        }
        MaskKind::Beam => fill(0., 0., 2_f32.min(w), h),
        MaskKind::CursorUnderline => fill(0., (h - 2.).max(0.), w, h),
    }
    pixels
}
