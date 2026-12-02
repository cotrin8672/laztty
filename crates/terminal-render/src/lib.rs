//! Physical-pixel terminal grid drawn to a premultiplied DirectComposition visual.
#![cfg(windows)]

#[cfg(test)]
mod audit;
mod grid;
mod surface;
mod text;
#[cfg(test)]
mod trial;

use grid::{color, rect};
use laztty_core::{CursorShape, Frame};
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
        let surface = Surface::new(&factory, &tree, size)?;
        let write = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let font = Font::new(write, dpi, font_family, font_points)?;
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
        })
    }

    pub fn cell_size(&self) -> (u32, u32) {
        (self.font.width as u32, self.font.height as u32)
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
            let font = Font::new(self.font.factory.clone(), dpi, family, points)?;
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
                    self.surface = Surface::new(&self.factory, &self.tree, size)?;
                }
                result => result?,
            }
            self.size = size;
        }
        Ok(())
    }

    pub fn paint(&mut self, frame: &Frame) -> Result<()> {
        match self.draw(frame) {
            Err(err) if device_lost(&err) => {
                self.surface = Surface::new(&self.factory, &self.tree, self.size)?;
                self.draw(frame)
            }
            result => result,
        }
    }

    fn draw(&mut self, frame: &Frame) -> Result<()> {
        self.draw_cells(frame)?;
        self.surface.present()
    }

    fn draw_cells(&mut self, frame: &Frame) -> Result<()> {
        self.draw_cells_with_options(
            frame,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        )
    }

    fn draw_cells_with_options(
        &mut self,
        frame: &Frame,
        text_options: D2D1_DRAW_TEXT_OPTIONS,
    ) -> Result<()> {
        let target: &ID2D1RenderTarget = &self.surface.target;
        let brush = &self.surface.brush;
        let (w, h) = (self.font.width, self.font.height);
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F {
                a: self.opacity,
                ..color(frame.default_bg)
            }));
        }
        let contents = (|| -> Result<()> {
            for (y, row) in frame.cells.chunks(frame.cols.max(1) as usize).enumerate() {
                let top = y as f32 * h;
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
                            target.FillRectangle(
                                &rect(left as f32 * w, top, end as f32 * w, top + h),
                                brush,
                            );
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
                    let mut fg = cell.fg;
                    if cursor.is_some_and(|c| c.shape == CursorShape::Block) {
                        unsafe {
                            brush.SetColor(&color(frame.default_fg));
                            target.FillRectangle(&rect(left, top, right, top + h), brush);
                        }
                        fg = cell.bg;
                    }
                    unsafe { brush.SetColor(&color(fg)) };
                    if !cell.wide_spacer
                        && !cell.text.is_empty()
                        && cell.text != " "
                        && !self
                            .symbols
                            .draw(target, brush, &cell.text, left, top, w, h)
                    {
                        let layout = self.font.layout(&cell.text, cell.bold, cell.italic, span)?;
                        layout.draw(
                            target,
                            brush,
                            &rect(left, top, right, top + h),
                            text_options,
                        );
                    }
                    unsafe {
                        if cell.underline {
                            target.FillRectangle(
                                &rect(left, top + h - 2., right, top + h - 1.),
                                brush,
                            );
                        }
                        if cell.strikeout {
                            let mid = top + (h / 2.).floor();
                            target.FillRectangle(&rect(left, mid, right, mid + 1.), brush);
                        }
                        if let Some(c) = cursor {
                            brush.SetColor(&color(frame.default_fg));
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
            Ok(())
        })();
        let end = unsafe { target.EndDraw(None, None) };
        end.and(contents)
    }
}
