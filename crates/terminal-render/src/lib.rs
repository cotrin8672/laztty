//! Physical-pixel terminal grid drawn to a premultiplied DirectComposition visual.
#![cfg(windows)]

#[cfg(test)]
mod audit;
mod glyph_mask;
mod grid;
mod surface;
mod text;
#[cfg(test)]
mod trial;

use grid::{color, rect};
use laztty_core::{Cell, CursorShape, Frame};
use surface::{Surface, Tree, device_lost};
use text::Font;
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{Direct2D::Common::*, Direct2D::*, DirectWrite::*},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::Result,
};

pub struct Renderer {
    tree: Tree,
    factory: ID2D1Factory1,
    surface: Surface,
    size: D2D_SIZE_U,
    font: Font,
    symbols: grid::Symbols,
    opacity: f32,
    font_family: Option<String>,
    font_points: f32,
    status_line: Option<Vec<Cell>>,
    fullscreen_layout: bool,
}

impl Renderer {
    /// Query the DXGI device that owns the currently bound composition swap chain.
    pub fn adapter_info(&self) -> Result<String> {
        self.surface.adapter_info()
    }
    /// # Safety
    /// Caller must provide a live HWND on this thread for the lifetime of the renderer.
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
        let size = D2D_SIZE_U {
            width: client.right.max(1) as _,
            height: client.bottom.max(1) as _,
        };
        let factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let tree = Tree::new(hwnd)?;
        let write = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let surface = Surface::new(&factory, &write, &tree, size)?;
        let font = Font::new(write, dpi, font_family, font_points, false)?;
        let symbols = grid::Symbols::new(&factory, font.width, font.height)?;
        Ok(Self {
            tree,
            factory,
            surface,
            size,
            font,
            symbols,
            opacity: opacity.clamp(0., 1.),
            font_family: font_family.map(str::to_owned),
            font_points,
            status_line: None,
            fullscreen_layout: false,
        })
    }

    pub fn cell_size(&self) -> (u32, u32) {
        (self.font.width as u32, self.font.height as u32)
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
            self.font.dpi.div_ceil(96)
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
            ((12 * self.font.dpi + 48) / 96).min(cell_height.saturating_sub(1))
        } else {
            0
        };
        u32::from(rows) * cell_height + self.reserved_height() + gap
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        self.font.set_synthetic_bold(enabled);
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
        if self.font.dpi != dpi
            || self.font_family.as_deref() != family
            || self.font_points != points
        {
            let font = Font::new(
                self.font.factory.clone(),
                dpi,
                family,
                points,
                self.font.synthetic_bold,
            )?;
            let symbols = grid::Symbols::new(&self.factory, font.width, font.height)?;
            self.font = font;
            self.symbols = symbols;
            self.font_family = family.map(str::to_owned);
            self.font_points = points;
        }
        self.opacity = opacity;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<()> {
        if dpi != self.font.dpi {
            let font = Font::new(
                self.font.factory.clone(),
                dpi,
                self.font_family.as_deref(),
                self.font_points,
                self.font.synthetic_bold,
            )?;
            self.symbols = grid::Symbols::new(&self.factory, font.width, font.height)?;
            self.font = font;
        }
        let size = D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        };
        if self.size != size {
            match self.surface.resize(size) {
                Err(err) if device_lost(&err) => {
                    self.font.discard_bitmaps();
                    self.surface =
                        Surface::new(&self.factory, &self.font.factory, &self.tree, size)?;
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

    /// The host owns blink timing. An unfocused pane always outlines its cursor cell.
    pub fn paint_with_cursor_focus(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        match self.draw(frame, focused) {
            Err(err) if device_lost(&err) => {
                self.font.discard_bitmaps();
                self.surface =
                    Surface::new(&self.factory, &self.font.factory, &self.tree, self.size)?;
                self.draw(frame, focused)
            }
            result => result,
        }
    }

    fn draw(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        self.draw_cells_with_cursor(frame, focused)?;
        self.surface.present()
    }

    #[cfg(test)]
    fn draw_cells(&mut self, frame: &Frame) -> Result<()> {
        self.draw_cells_with_cursor(frame, true)
    }

    fn draw_cells_with_cursor(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        self.draw_cells_with_options(
            frame,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            focused,
        )
    }

    fn draw_cells_with_options(
        &mut self,
        frame: &Frame,
        text_options: D2D1_DRAW_TEXT_OPTIONS,
        focused: bool,
    ) -> Result<()> {
        let content_top = self.content_top() as f32;
        let target: &ID2D1RenderTarget = &self.surface.target;
        let brush = &self.surface.brush;
        let (w, h) = (self.font.width, self.font.height);
        if let Some(face) = &mut self.font.glyph_face {
            face.prepare(
                target,
                frame.cells.iter().chain(self.status_line.iter().flatten()),
                self.font.synthetic_bold,
            )?;
        }
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F {
                a: self.opacity,
                ..color(frame.default_bg)
            }));
        }
        let contents = (|| -> Result<()> {
            let rows = frame.cells.chunks(frame.cols.max(1) as usize);
            for (y, row) in rows.chain(self.status_line.as_deref()).enumerate() {
                let status = y >= usize::from(frame.rows);
                let top = if status {
                    self.size.height as f32 - h
                } else {
                    content_top + y as f32 * h
                };
                let mut left = 0;
                while left < row.len() {
                    let bg = row[left].bg;
                    let mut end = left + 1;
                    while end < row.len()
                        && row[end].bg == bg
                        && row[end].default_background == row[left].default_background
                    {
                        end += 1;
                    }
                    if !row[left].default_background {
                        unsafe {
                            brush.SetColor(&color(bg));
                            let right = if status && end == row.len() {
                                self.size.width as f32
                            } else {
                                end as f32 * w
                            };
                            target
                                .FillRectangle(&rect(left as f32 * w, top, right, top + h), brush);
                        }
                    }
                    left = end;
                }
                for (x, cell) in row.iter().enumerate() {
                    let left = x as f32 * w;
                    let span = if cell.wide { 2 } else { 1 };
                    let right = left + span as f32 * w;
                    let cursor = frame
                        .cursor
                        .as_ref()
                        .filter(|c| c.col as usize == x && c.row as usize == y);
                    let has_glyph = !cell.wide_spacer && !cell.text.is_empty() && cell.text != " ";
                    // The row's background runs are already painted.
                    if !has_glyph && cell.underline.is_none() && !cell.strikeout && cursor.is_none()
                    {
                        continue;
                    }
                    let mut fg = cell.fg;
                    if focused && cursor.is_some_and(|c| c.shape == CursorShape::Block) {
                        unsafe {
                            brush.SetColor(&color(frame.cursor_bg));
                            target.FillRectangle(&rect(left, top, right, top + h), brush);
                        }
                        fg = frame.cursor_fg;
                    }
                    // Descenders remain legible where they cross a diagnostic's underline.
                    if let Some(line) = cell.underline
                        && !cell.wide_spacer
                    {
                        unsafe { brush.SetColor(&color(line.color.unwrap_or(fg))) };
                        for col in 0..span {
                            let x = left + col as f32 * w;
                            grid::draw_underline(
                                target,
                                brush,
                                line.style,
                                rect(x, top, x + w, top + h),
                            );
                        }
                    }
                    unsafe { brush.SetColor(&color(fg)) };
                    if has_glyph
                        && !self
                            .symbols
                            .draw(target, brush, &cell.text, left, top, w, h)
                    {
                        // A one-column icon can have a wider outline. Backgrounds
                        // are already in place; subsequent glyphs and cursors
                        // paint over its overhang at their original positions.
                        let ink_span = if text::is_icon(&cell.text) { 2 } else { span };
                        let bounds = rect(left, top, left + ink_span as f32 * w, top + h);
                        let drawn = match &mut self.font.glyph_face {
                            Some(face) => {
                                face.draw(target, brush, cell, &bounds, self.font.synthetic_bold)?
                            }
                            None => false,
                        };
                        if !drawn {
                            self.font
                                .layout(&cell.text, cell.bold, cell.italic, ink_span)?
                                .draw(target, brush, &bounds, text_options);
                        }
                    }
                    unsafe {
                        if cell.strikeout {
                            let mid = top + (h / 2.).floor();
                            target.FillRectangle(&rect(left, mid, right, mid + 1.), brush);
                        }
                        if let Some(c) = cursor {
                            brush.SetColor(&color(frame.cursor_border));
                            if !focused
                                || (c.shape == CursorShape::Block
                                    && frame.cursor_border != frame.cursor_bg)
                            {
                                target.DrawRectangle(
                                    &rect(left + 0.5, top + 0.5, right - 0.5, top + h - 0.5),
                                    brush,
                                    1.,
                                    None,
                                );
                            }
                            if focused {
                                match c.shape {
                                    CursorShape::Beam => target
                                        .FillRectangle(&rect(left, top, left + 2., top + h), brush),
                                    CursorShape::Underline => target.FillRectangle(
                                        &rect(left, top + h - 2., right, top + h),
                                        brush,
                                    ),
                                    CursorShape::Block => (),
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        let end = unsafe { target.EndDraw(None, None) };
        end.and(contents)
    }
}
