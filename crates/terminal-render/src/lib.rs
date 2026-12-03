//! Sugarloaf terminal grids presented through a premultiplied wgpu composition surface.
#![cfg(windows)]

#[cfg(test)]
mod audit;
mod gpu_surface;
mod grid;
#[cfg(test)]
mod ligature_gpu;
mod ligatures;
#[cfg(test)]
mod native_text;
mod sugar_grid;
mod sugar_text;
mod text;
#[cfg(test)]
mod trial;

pub use gpu_surface::CompositionOverlay;
use gpu_surface::GpuSurface;
use laztty_core::{Cell, Cursor, Frame, Rgb};
use sugar_grid::{GridCursor, GridCursors, GridPlacement, SugarGrid};
use sugar_text::GlyphRasterizer;
use windows::{
    Win32::{
        Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT},
        Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::Result,
};

/// Body-grid focus metadata; footer rendering remains independent.
pub struct PaneFocus {
    /// Active cell rectangle: x, y, width, height.
    pub active: [u16; 4],
    /// Sorted row-major cell indices whose divider colors remain unchanged.
    pub dividers: Vec<usize>,
}

pub struct Renderer {
    body: SugarGrid,
    footer: Option<SugarGrid>,
    surface: GpuSurface,
    glyphs: GlyphRasterizer,
    size: (u32, u32),
    font_family: Option<String>,
    font_points: f32,
    opacity: f32,
    status_line: Option<Vec<Cell>>,
    fullscreen_layout: bool,
    pane_focus: Option<PaneFocus>,
    #[cfg(test)]
    last_texture: Option<wgpu::Texture>,
}

impl Renderer {
    pub fn adapter_info(&self) -> Result<String> {
        self.surface.adapter_info()
    }

    /// Attach a visual on the window thread. Drop it before the renderer.
    pub fn add_composition_overlay(&self) -> Result<CompositionOverlay> {
        self.surface.add_composition_overlay()
    }

    /// # Safety
    /// The HWND must remain live on this thread for the lifetime of the renderer.
    pub unsafe fn new(
        hwnd: isize,
        dpi: u32,
        opacity: f32,
        font_family: Option<&str>,
        font_points: f32,
    ) -> Result<Self> {
        let hwnd = HWND(hwnd as _);
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client)? };
        let size = (client.right.max(1) as u32, client.bottom.max(1) as u32);
        let surface = GpuSurface::new(hwnd, size.0, size.1)?;
        let glyphs = GlyphRasterizer::new(dpi, font_family, font_points, false)?;
        let body = SugarGrid::new(&surface.device, &surface.queue, surface.format, 1, 1);
        Ok(Self {
            body,
            footer: None,
            surface,
            glyphs,
            size,
            font_family: font_family.map(str::to_owned),
            font_points,
            opacity: opacity.clamp(0., 1.),
            status_line: None,
            fullscreen_layout: false,
            pane_focus: None,
            #[cfg(test)]
            last_texture: None,
        })
    }
    pub fn cell_size(&self) -> (u32, u32) {
        self.glyphs.cell_size()
    }

    pub fn set_pane_focus(&mut self, focus: Option<PaneFocus>) {
        self.pane_focus = focus;
    }

    pub fn show_status_line(&mut self, visible: bool) {
        if visible {
            self.status_line.get_or_insert_with(Vec::new);
        } else {
            self.status_line = None;
        }
    }

    pub fn status_cells(&mut self) -> Option<&mut Vec<Cell>> {
        self.status_line.as_mut()
    }

    pub fn set_fullscreen_layout(&mut self, fullscreen: bool) {
        self.fullscreen_layout = fullscreen;
    }

    pub fn content_top(&self) -> u32 {
        if self.status_line.is_some() && !self.fullscreen_layout {
            self.glyphs.font.dpi.div_ceil(96)
        } else {
            0
        }
    }

    pub fn reserved_height(&self) -> u32 {
        if self.status_line.is_some() {
            self.content_top() + self.cell_size().1
        } else {
            0
        }
    }

    pub fn initial_client_height(&self, rows: u16) -> u32 {
        // The restored profile window starts with a 12-DIP gap. A partial
        // cell there becomes usable when a resize or zoom makes it fit.
        let cell_height = self.cell_size().1;
        let gap = if self.status_line.is_some() {
            ((12 * self.glyphs.font.dpi + 48) / 96).min(cell_height.saturating_sub(1))
        } else {
            0
        };
        u32::from(rows) * cell_height + self.reserved_height() + gap
    }

    fn clear_glyph_caches(&mut self) {
        self.body.clear_cache();
        if let Some(footer) = &mut self.footer {
            footer.clear_cache();
        }
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.glyphs.font.synthetic_bold != enabled {
            self.glyphs.font.set_synthetic_bold(enabled);
            self.clear_glyph_caches();
        }
    }

    pub fn reconfigure(
        &mut self,
        dpi: u32,
        opacity: f32,
        family: Option<&str>,
        points: f32,
    ) -> Result<()> {
        if !points.is_finite() || points <= 0. || !(0.0..=1.0).contains(&opacity) {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        if dpi != self.glyphs.font.dpi
            || family != self.font_family.as_deref()
            || points != self.font_points
        {
            self.glyphs
                .reconfigure(dpi, family, points, self.glyphs.font.synthetic_bold)?;
            self.font_family = family.map(str::to_owned);
            self.font_points = points;
            self.clear_glyph_caches();
        }
        self.opacity = opacity;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<()> {
        if dpi != self.glyphs.font.dpi {
            self.glyphs.reconfigure(
                dpi,
                self.font_family.as_deref(),
                self.font_points,
                self.glyphs.font.synthetic_bold,
            )?;
            self.clear_glyph_caches();
        }
        let size = (width, height);
        if self.size != size {
            match self.surface.resize(width, height) {
                Err(e) if Self::device_lost(&e) => {
                    self.rebuild()?;
                    self.surface.resize(width, height)?;
                }
                result => result?,
            }
            self.size = size;
        }
        Ok(())
    }

    pub fn paint(&mut self, frame: &Frame) -> Result<()> {
        self.paint_with_cursor_focus(frame, true)
    }

    pub fn paint_with_cursor_focus(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        self.paint_with_inactive_cursors(frame, focused, &[])
    }

    /// Inactive pane cursors are steady outlines in the same cell grid and GPU batch.
    pub fn paint_with_inactive_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
    ) -> Result<()> {
        match self.present_frame(frame, focused, inactive) {
            Err(err) if Self::device_lost(&err) => {
                self.rebuild()?;
                self.present_frame(frame, focused, inactive)
            }
            result => result,
        }
    }

    fn device_lost(error: &windows::core::Error) -> bool {
        matches!(
            error.code(),
            DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | D2DERR_RECREATE_TARGET
        )
    }

    fn rebuild(&mut self) -> Result<()> {
        self.surface.rebuild()?;
        self.body = SugarGrid::new(
            &self.surface.device,
            &self.surface.queue,
            self.surface.format,
            1,
            1,
        );
        self.footer = None;
        Ok(())
    }

    fn present_frame(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
    ) -> Result<()> {
        let Some(output) = self.surface.acquire()? else {
            return Ok(());
        };
        let view = output.texture.create_view(&Default::default());
        self.render_with_cursors(frame, focused, &view, inactive)?;
        self.surface.present(output)
    }

    #[cfg(test)]
    fn render_to(&mut self, frame: &Frame, focused: bool, view: &wgpu::TextureView) -> Result<()> {
        self.render_with_cursors(frame, focused, view, &[])
    }

    fn render_with_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
        inactive: &[(Cursor, Rgb)],
    ) -> Result<()> {
        let origin_y = self.content_top();
        let cursor = frame.cursor.as_ref().map(|cursor| GridCursor {
            cursor: *cursor,
            foreground: frame.cursor_fg,
            background: frame.cursor_bg,
            border: frame.cursor_border,
            focused,
        });
        self.body.prepare(
            &mut self.glyphs,
            &frame.cells,
            frame.cols,
            frame.rows,
            GridPlacement {
                viewport: self.size,
                origin: (0, origin_y),
            },
            GridCursors {
                active: cursor,
                inactive,
                caret: frame.input_position,
                selection: &frame.selection,
                pane: self.pane_focus.as_ref().map(|focus| sugar_grid::GridPane {
                    focus,
                    opacity: self.opacity,
                }),
            },
        )?;
        let (cw, ch) = self.cell_size();
        if let Some(row) = self.status_line.as_mut().filter(|row| !row.is_empty()) {
            let footer = self.footer.get_or_insert_with(|| {
                SugarGrid::new(
                    &self.surface.device,
                    &self.surface.queue,
                    self.surface.format,
                    1,
                    1,
                )
            });
            // Paint the status background through the final partial column.
            let cols = self.size.0.div_ceil(cw).min(u32::from(u16::MAX)) as u16;
            let original_len = row.len();
            if let Some(last) = row.last().filter(|_| original_len < usize::from(cols)) {
                let mut fill = last.clone();
                fill.text.clear();
                fill.underline = None;
                fill.strikeout = false;
                fill.wide = false;
                fill.wide_spacer = false;
                row.resize(usize::from(cols), fill);
            }
            let result = footer.prepare(
                &mut self.glyphs,
                row,
                cols,
                1,
                GridPlacement {
                    viewport: self.size,
                    origin: (0, self.size.1.saturating_sub(ch)),
                },
                GridCursors::default(),
            );
            row.truncate(original_len);
            result?;
        } else {
            self.footer = None;
        }
        let mut encoder = self
            .surface
            .device
            .create_command_encoder(&Default::default());
        {
            let alpha = f64::from(self.opacity);
            let channel = |value: u8| f64::from(value) / 255. * alpha;
            let bg = frame.default_bg;
            let clear = wgpu::Color {
                r: channel(bg.r),
                g: channel(bg.g),
                b: channel(bg.b),
                a: alpha,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal cells"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.body.draw(&mut pass);
            if let Some(footer) = &mut self.footer {
                footer.draw(&mut pass);
            }
        }
        self.surface.queue.submit([encoder.finish()]);
        Ok(())
    }
}
