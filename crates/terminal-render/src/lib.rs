//! Sugarloaf terminal grids presented through a premultiplied wgpu composition surface.
#![cfg(windows)]

#[cfg(test)]
mod audit;
mod background;
mod composition_surface;
mod geometry;
mod gpu_surface;
mod grid;
mod images;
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

use background::{BackgroundStyle, WindowBackground};
pub use geometry::GridPlacement;
pub use gpu_surface::CompositionOverlay;
use gpu_surface::GpuSurface;
use images::ImageRenderer;
pub use images::PaneImage;
use laztty_core::{Cell, Cursor, Frame, ImageLayer, Rgb};
use sugar_grid::{GridCursor, GridCursors, SugarGrid};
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
#[derive(Clone, PartialEq, Eq)]
pub struct PaneFocus {
    /// Active cell rectangle: x, y, width, height.
    pub active: [u16; 4],
    /// Sorted row-major cell indices whose divider colors remain unchanged.
    pub dividers: Vec<usize>,
    /// Default colors of the visible panes, positioned in the stitched grid.
    pub backgrounds: Vec<PaneBackground>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PaneBackground {
    pub rect: [u16; 4],
    pub color: Rgb,
}

/// Cells of a moving pane, with the preceding history row prepended.
pub struct ScrolledPane {
    pub rect: [u16; 4],
    pub offset: u32,
    pub active: bool,
    pub frame: Frame,
}

#[derive(Default)]
struct FrameOverlays<'a> {
    inactive: &'a [(Cursor, Rgb)],
    scrolled: &'a [ScrolledPane],
    images: &'a [PaneImage],
}

pub struct Renderer {
    body: SugarGrid,
    footer: Option<SugarGrid>,
    scrolled: Vec<SugarGrid>,
    images: Option<ImageRenderer>,
    background: WindowBackground,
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

    /// Attach a socket WebView between default backgrounds and terminal cells.
    pub fn add_terminal_webview(&mut self) -> Result<CompositionOverlay> {
        self.with_device_recovery(|renderer| renderer.surface.add_terminal_webview())
    }

    /// Submit pending composition edits together on the window thread.
    pub fn commit_composition(&self) -> Result<()> {
        self.surface.commit_composition()
    }

    /// Whether a visual edit still awaits a submitted composition frame.
    pub fn composition_pending(&self) -> bool {
        self.surface.composition_pending()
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
        let body = SugarGrid::new(&surface.device, &surface.queue, surface.format);
        Ok(Self {
            body,
            footer: None,
            scrolled: Vec::new(),
            images: None,
            background: WindowBackground::default(),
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
        for pane in &mut self.scrolled {
            pane.clear_cache();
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
            self.with_device_recovery(|renderer| renderer.surface.resize(width, height))?;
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
        self.paint_with_scroll(frame, focused, inactive, &[])
            .map(|_| ())
    }

    pub fn paint_with_scroll(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
    ) -> Result<bool> {
        self.paint_with_scroll_and_images(frame, focused, inactive, scrolled, &[])
    }

    /// Render graphics in each pane's native back-to-front order within each layer.
    /// The pane clips are disjoint.
    pub fn paint_with_scroll_and_images(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
    ) -> Result<bool> {
        self.with_device_recovery(|renderer| {
            renderer.present_frame(
                frame,
                focused,
                FrameOverlays {
                    inactive,
                    scrolled,
                    images,
                },
            )
        })
    }

    /// Release cached image textures when a pane is removed.
    pub fn forget_pane_images(&mut self, pane_id: u64) {
        if let Some(images) = &mut self.images {
            images.forget_pane(pane_id);
        }
    }

    fn with_device_recovery<T>(
        &mut self,
        mut operation: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<T> {
        match operation(self) {
            Err(error) if Self::device_lost(&error) => {
                self.rebuild()?;
                operation(self)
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
        self.background = WindowBackground::default();
        self.images = None;
        self.surface.rebuild()?;
        self.body = SugarGrid::new(
            &self.surface.device,
            &self.surface.queue,
            self.surface.format,
        );
        self.footer = None;
        self.scrolled.clear();
        Ok(())
    }

    fn present_frame(
        &mut self,
        frame: &Frame,
        focused: bool,
        overlays: FrameOverlays<'_>,
    ) -> Result<bool> {
        let Some(output) = self.surface.acquire()? else {
            return Ok(false);
        };
        let style = self.background_style(frame);
        let background = if self.surface.has_background()
            && (self.surface.background_needs_paint()
                || self.background.needs_paint(style, self.pane_focus.as_ref()))
        {
            let Some(output) = self.surface.acquire_background()? else {
                return Ok(false);
            };
            Some(output)
        } else {
            None
        };
        let target = output.texture().create_view(&Default::default());
        let default_bg = background
            .as_ref()
            .map(|output| output.texture().create_view(&Default::default()));
        self.render_with_cursors(frame, focused, &target, default_bg.as_ref(), overlays)?;
        self.surface.present(output, background)?;
        if default_bg.is_some() {
            self.background.remember(style, self.pane_focus.as_ref());
        }
        self.commit_composition()?;
        Ok(true)
    }

    #[cfg(test)]
    fn render_to(&mut self, frame: &Frame, focused: bool, view: &wgpu::TextureView) -> Result<()> {
        self.render_with_cursors(frame, focused, view, None, FrameOverlays::default())
    }

    fn background_style(&self, frame: &Frame) -> BackgroundStyle {
        BackgroundStyle {
            color: frame.default_bg,
            opacity: self.opacity,
            placement: self.grid_placement(),
            grid_size: (frame.cols, frame.rows),
            cell_size: self.cell_size(),
        }
    }

    pub fn grid_placement(&self) -> GridPlacement {
        GridPlacement {
            viewport: self.size,
            origin: (0, self.content_top() as i32),
        }
    }

    fn render_with_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
        default_bg: Option<&wgpu::TextureView>,
        FrameOverlays {
            inactive,
            scrolled,
            images,
        }: FrameOverlays<'_>,
    ) -> Result<()> {
        let style = self.background_style(frame);
        let layered = self.surface.has_background();
        if !images.is_empty() {
            self.images.get_or_insert_with(|| {
                ImageRenderer::new(&self.surface.device, self.surface.format)
            });
        }
        let images = self.images.as_mut().and_then(|renderer| {
            renderer.prepare(&self.surface.device, &self.surface.queue, self.size, images);
            renderer.has_draws().then_some(&*renderer)
        });
        let images_under_bg = images.is_some_and(ImageRenderer::draws_below_background);
        let pane_opacity = if layered || images_under_bg {
            0.
        } else {
            self.opacity
        };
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
            style.placement,
            GridCursors {
                active: cursor,
                inactive,
                caret: frame.input_position,
                selection: &frame.selection,
                pane: self.pane_focus.as_ref().map(|focus| sugar_grid::GridPane {
                    focus,
                    opacity: pane_opacity,
                }),
            },
        )?;
        let (cw, ch) = style.cell_size;
        let visible_panes = self
            .pane_focus
            .as_ref()
            .map_or(1, |focus| focus.backgrounds.len());
        self.scrolled.truncate(visible_panes.max(scrolled.len()));
        while self.scrolled.len() < scrolled.len() {
            self.scrolled.push(SugarGrid::new(
                &self.surface.device,
                &self.surface.queue,
                self.surface.format,
            ));
        }
        for (grid, pane) in self.scrolled.iter_mut().zip(scrolled) {
            let frame = &pane.frame;
            let [x, y, _, _] = pane.rect;
            let mut placement = style.placement.at_cell((x, y), (cw, ch));
            placement.origin.1 += pane.offset as i32 - ch as i32;
            let focus = PaneFocus {
                active: [
                    0,
                    0,
                    u16::from(pane.active) * frame.cols,
                    u16::from(pane.active) * frame.rows,
                ],
                dividers: Vec::new(),
                backgrounds: Vec::new(),
            };
            grid.prepare(
                &mut self.glyphs,
                &frame.cells,
                frame.cols,
                frame.rows,
                placement,
                GridCursors {
                    active: frame.cursor.map(|cursor| GridCursor {
                        cursor,
                        foreground: frame.cursor_fg,
                        background: frame.cursor_bg,
                        border: frame.cursor_border,
                        focused: pane.active && focused,
                    }),
                    caret: frame.input_position,
                    selection: &frame.selection,
                    pane: Some(sugar_grid::GridPane {
                        focus: &focus,
                        opacity: 0.,
                    }),
                    ..GridCursors::default()
                },
            )?;
        }
        if let Some(row) = self.status_line.as_mut().filter(|row| !row.is_empty()) {
            let footer = self.footer.get_or_insert_with(|| {
                SugarGrid::new(
                    &self.surface.device,
                    &self.surface.queue,
                    self.surface.format,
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
                    origin: (0, self.size.1.saturating_sub(ch) as i32),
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
        if let Some(view) = default_bg {
            let mut pass = color_pass(
                &mut encoder,
                "terminal default background",
                view,
                style.clear_color(),
            );
            self.background
                .draw(&mut pass, &self.surface, style, self.pane_focus.as_ref());
        }
        {
            let clear = if layered {
                wgpu::Color::TRANSPARENT
            } else {
                style.clear_color()
            };
            let mut pass = color_pass(&mut encoder, "terminal cells", view, clear);
            let clips = scrolled.iter().map(|pane| {
                let [x, y, cols, rows] = pane.rect;
                style
                    .placement
                    .at_cell((x, y), (cw, ch))
                    .clip_grid((cols, rows), (cw, ch))
            });
            if let Some(images) = images {
                if images_under_bg {
                    if !layered {
                        self.background.draw(
                            &mut pass,
                            &self.surface,
                            style,
                            self.pane_focus.as_ref(),
                        );
                    }
                    images.draw(&mut pass, self.size, ImageLayer::BelowBackground);
                    self.body.draw_background_over(&mut pass, None);
                } else {
                    self.body.draw_background(&mut pass);
                }
                for (grid, clip) in self.scrolled.iter_mut().zip(clips.clone()) {
                    if let Some(clip) = clip {
                        grid.draw_background_over(&mut pass, Some(clip));
                    }
                }
                images.draw(&mut pass, self.size, ImageLayer::BelowText);
                self.body.draw_text(&mut pass, None);
                for (grid, clip) in self.scrolled.iter_mut().zip(clips) {
                    if let Some(clip) = clip {
                        grid.draw_text(&mut pass, Some(clip));
                    }
                }
                images.draw(&mut pass, self.size, ImageLayer::AboveText);
            } else {
                self.body.draw(&mut pass);
                for (grid, clip) in self.scrolled.iter_mut().zip(clips) {
                    if let Some(clip) = clip {
                        grid.draw_scrolled(&mut pass, clip);
                    }
                }
            }
            if let Some(footer) = &mut self.footer {
                footer.draw(&mut pass);
            }
        }
        self.surface.queue.submit([encoder.finish()]);
        Ok(())
    }
}

fn color_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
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
    })
}
