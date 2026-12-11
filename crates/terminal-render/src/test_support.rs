//! Shared test fixtures, offscreen DX12 helpers, and GPU readback harness.
use laztty_core::{Cell, Frame, Modes, Rgb};
use std::{error::Error, sync::Arc};

#[cfg(feature = "gpu-audit")]
use crate::{FrameOverlays, Renderer};
#[cfg(feature = "gpu-audit")]
use windows::{
    Win32::{Foundation::HWND, UI::WindowsAndMessaging::*},
    core::{PCWSTR, Result, w},
};

pub(crate) fn cell_with_colors(text: &str, fg: Rgb, bg: Rgb) -> Cell {
    Cell {
        text: text.into(),
        fg,
        bg,
        default_background: true,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    }
}

pub(crate) fn fixture_frame() -> Frame {
    let default_bg = Rgb {
        r: 24,
        g: 24,
        b: 24,
    };
    let default_fg = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    let cells = (0..120 * 36)
        .map(|i| {
            let mut cell = cell_with_colors(
                ["A", "/", "\\", "─", "日", ""][i % 6],
                default_fg,
                default_bg,
            );
            cell.wide = i % 6 == 4;
            cell.wide_spacer = i % 6 == 5;
            cell
        })
        .collect();
    Frame {
        cols: 120,
        rows: 36,
        cells: Arc::new(cells),
        cursor: None,
        extra_cursors: Vec::new(),
        input_position: None,
        cursor_fg: default_bg,
        cursor_bg: default_fg,
        cursor_border: default_fg,
        selection: Vec::new(),
        title: String::new(),
        user_vars: Default::default(),
        progress: None,
        directory: None,
        scroll_offset: 0,
        scroll_fraction: 0.,
        preceding: None,
        default_fg,
        default_bg,
        modes: Modes::default(),
        inline_anchor: None,
        webviews: Vec::new(),
        sized_text: Vec::new(),
        images: Vec::new(),
        next_image_frame: None,
    }
}

pub(crate) fn dx12_device(
    power_preference: wgpu::PowerPreference,
    force_fallback_adapter: bool,
) -> std::result::Result<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo), Box<dyn Error>> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface: None,
        force_fallback_adapter,
        ..Default::default()
    }))?;
    let info = adapter.get_info();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    Ok((device, queue, info))
}

pub(crate) fn warp_device() -> (wgpu::Device, wgpu::Queue) {
    let (device, queue, _) =
        dx12_device(wgpu::PowerPreference::LowPower, true).expect("WARP DX12 device");
    (device, queue)
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn blank_frame(cols: u16, rows: u16) -> Frame {
    let mut frame = fixture_frame();
    let mut blank = frame.cells[0].clone();
    blank.text.clear();
    blank.wide = false;
    blank.wide_spacer = false;
    frame.cols = cols;
    frame.rows = rows;
    frame.cells = Arc::new(vec![blank; usize::from(cols) * usize::from(rows)]);
    frame
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn bgra(color: Rgb) -> [u8; 4] {
    [color.b, color.g, color.r, 255]
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn pixel(pixels: &[[u8; 4]], width: u32, x: u32, y: u32) -> [u8; 4] {
    pixels[(y * width + x) as usize]
}

#[cfg(feature = "gpu-audit")]
pub(crate) struct HiddenWindow(pub(crate) HWND);

#[cfg(feature = "gpu-audit")]
impl HiddenWindow {
    pub(crate) fn new(title: PCWSTR) -> Result<Self> {
        Self::with_size(title, 160, 160)
    }

    pub(crate) fn with_size(title: PCWSTR, width: i32, height: i32) -> Result<Self> {
        // SAFETY: `title` is a valid null-terminated UTF-16 string and creates a hidden test window.
        Ok(Self(unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                title,
                WS_POPUP,
                0,
                0,
                width,
                height,
                None,
                None,
                None,
                None,
            )?
        }))
    }

    pub(crate) fn is_visible(&self) -> bool {
        // SAFETY: `self.0` is a live HWND owned by `HiddenWindow`.
        unsafe { IsWindowVisible(self.0) }.as_bool()
    }
}

#[cfg(feature = "gpu-audit")]
impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned HWND created in `HiddenWindow::with_size` and destroyed once on drop.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[cfg(feature = "gpu-audit")]
impl Renderer {
    pub(crate) fn draw_cells(&mut self, frame: &Frame) -> Result<()> {
        self.draw_cells_with_cursor(frame, true)
    }

    pub(crate) fn draw_cells_with_cursor(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        let texture = self.readback_texture();
        let view = texture.create_view(&Default::default());
        self.render_to(frame, focused, &view)?;
        self.last_texture = Some(texture);
        Ok(())
    }

    pub(crate) fn capture_readback(
        &mut self,
        frame: &Frame,
        focused: bool,
        overlays: FrameOverlays<'_>,
        background: Option<&wgpu::TextureView>,
    ) -> Result<Vec<[u8; 4]>> {
        let texture = self.readback_texture();
        self.render_with_cursors(
            frame,
            focused,
            &texture.create_view(&Default::default()),
            background,
            overlays,
        )?;
        self.last_texture = Some(texture);
        read_pixels(self)
    }

    pub(crate) fn readback_texture(&self) -> wgpu::Texture {
        self.surface
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("terminal GPU readback fixture"),
                size: wgpu::Extent3d {
                    width: self.size.0,
                    height: self.size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.surface.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
    }
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn read_pixels(renderer: &Renderer) -> Result<Vec<[u8; 4]>> {
    let source = renderer
        .last_texture
        .as_ref()
        .expect("draw fixture before readback");
    read_texture(renderer, source)
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn read_texture(renderer: &Renderer, source: &wgpu::Texture) -> Result<Vec<[u8; 4]>> {
    use windows::{Win32::Foundation::E_FAIL, core::Error};
    let (width, height) = (source.width(), source.height());
    let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = renderer
        .surface
        .device
        .create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal readback buffer"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
    let mut encoder = renderer
        .surface
        .device
        .create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        source.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        source.size(),
    );
    renderer.surface.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |mapped| {
            let _ = tx.send(mapped);
        });
    renderer
        .surface
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    rx.recv()
        .unwrap()
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    let mut pixels: Vec<[u8; 4]> = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..width as usize * 4].as_chunks::<4>().0.iter().copied())
        .collect();
    if source.format() == wgpu::TextureFormat::Rgba8Unorm {
        for pixel in &mut pixels {
            pixel.swap(0, 2);
        }
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}
