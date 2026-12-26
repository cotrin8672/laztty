//! Shared test fixtures, offscreen DX12 helpers, and GPU readback harness.
use laztty_display::{Cell, Frame, Modes, Rgb, SmolStr};
use std::{error::Error, sync::Arc};

use crate::ready;
#[cfg(feature = "gpu-audit")]
use crate::{FrameOverlays, Renderer};
use windows::{
    Win32::{
        Foundation::{HMODULE, HWND},
        System::{
            LibraryLoader::{GetModuleFileNameW, LoadLibraryW},
            ProcessStatus::EnumProcessModules,
            Threading::GetCurrentProcess,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, PCWSTR, Result, w},
};

#[cfg(feature = "gpu-audit")]
pub(crate) fn place_chrome_row(renderer: &mut Renderer, cell: Cell, width: u32, y: u32) {
    use crate::{ChromeCells, ChromeLayer, ChromePlacement};
    let (cw, ch) = renderer.cell_size();
    let cols = u16::try_from(width.div_ceil(cw)).unwrap();
    let layer = ChromeLayer::Sidebar;
    renderer.set_chrome_cells(
        layer,
        ChromeCells {
            cols,
            rows: 1,
            offset: (0, 0),
            row_stride: 0,
            cells: vec![cell; usize::from(cols)],
        },
    );
    renderer.place_chrome(
        layer,
        Some(ChromePlacement {
            origin: (0, y as i32),
            clip: [0, y, width, ch],
        }),
    );
}

pub(crate) fn cell_with_colors(text: &str, fg: Rgb, bg: Rgb) -> Cell {
    Cell {
        text: SmolStr::new(text),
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
        webviews: Vec::new(),
        sized_text: Vec::new(),
        images: Vec::new(),
        next_image_frame: None,
    }
}

/// The `d3d10warp.dll` that CI pins, from Microsoft's redistributable WARP package.
const PINNED_WARP: &str = "LAZTTY_TEST_WARP";

/// Loads the pinned WARP, when CI names one, before D3D12 looks for `d3d10warp.dll`.
///
/// D3D12 loads WARP by name, so the module loaded here is the one it uses. The WARP in
/// Windows Server 2025 (10.0.26100.33648) reads past a table while compiling the pixel shader
/// for Kitty image draws; under full page heap every image test crashed in
/// `ShaderJIT::ReadPointerOperand`. WARP 1.0.23 from NuGet passes the same runs.
pub(crate) fn load_pinned_warp() {
    static LOADED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    LOADED.get_or_init(|| {
        let Some(path) = std::env::var_os(PINNED_WARP) else {
            return;
        };
        let path = std::path::PathBuf::from(path);
        // SAFETY: the argument is a null-terminated path, and the module stays loaded for the
        // rest of the process, as D3D12 expects of the WARP it uses.
        if let Err(error) = unsafe { LoadLibraryW(&HSTRING::from(path.as_path())) } {
            panic!("{PINNED_WARP}={}: {error}", path.display());
        }
    });
}

/// Every module of the process named `d3d10warp.dll`.
fn loaded_warp_modules() -> Vec<std::path::PathBuf> {
    let mut modules = vec![HMODULE::default(); 1024];
    let mut needed = 0;
    let size = u32::try_from(std::mem::size_of_val(modules.as_slice())).unwrap();
    // SAFETY: the buffer holds `size` bytes of module handles for the current process.
    unsafe { EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), size, &mut needed) }
        .expect("enumerate the modules of the test process");
    modules.truncate(needed as usize / std::mem::size_of::<HMODULE>());
    modules
        .into_iter()
        .filter_map(|module| {
            let mut name = [0u16; 1024];
            // SAFETY: `module` was just listed for this process and `name` is a writable buffer.
            let len = unsafe { GetModuleFileNameW(Some(module), &mut name) } as usize;
            let path = std::path::PathBuf::from(String::from_utf16_lossy(&name[..len]));
            path.file_name()
                .is_some_and(|file| file.eq_ignore_ascii_case("d3d10warp.dll"))
                .then_some(path)
        })
        .collect()
}

#[test]
#[ignore = "requires the pinned WARP that check_windows_native.py stages"]
fn the_warp_device_uses_the_pinned_warp() {
    let pinned = std::env::var_os(PINNED_WARP)
        .unwrap_or_else(|| panic!("{PINNED_WARP} names the d3d10warp.dll to test with"));
    let pinned = std::fs::canonicalize(pinned).unwrap();
    let _device = warp_device();
    let loaded: Vec<_> = loaded_warp_modules()
        .into_iter()
        .map(|path| std::fs::canonicalize(path).unwrap())
        .collect();
    assert_eq!(loaded, [pinned]);
}

pub(crate) fn dx12_device(
    power_preference: rune_gpu::PowerPreference,
    force_fallback_adapter: bool,
) -> std::result::Result<(rune_gpu::Device, rune_gpu::Queue, rune_gpu::AdapterInfo), Box<dyn Error>>
{
    load_pinned_warp();
    let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = rune_gpu::Backends::DX12;
    let instance = rune_gpu::Instance::new(descriptor);
    let adapter = ready(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
        power_preference,
        compatible_surface: None,
        force_fallback_adapter,
        ..Default::default()
    }))?;
    let info = adapter.get_info();
    let (device, queue) = ready(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))?;
    Ok((device, queue, info))
}

pub(crate) fn warp_device() -> (rune_gpu::Device, rune_gpu::Queue) {
    let (device, queue, _) =
        dx12_device(rune_gpu::PowerPreference::LowPower, true).expect("WARP DX12 device");
    (device, queue)
}

#[cfg(feature = "gpu-audit")]
pub(crate) fn blank_frame(cols: u16, rows: u16) -> Frame {
    let mut frame = fixture_frame();
    let mut blank = frame.cells[0].clone();
    blank.text = SmolStr::default();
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

pub(crate) struct HiddenWindow(pub(crate) HWND);

impl HiddenWindow {
    pub(crate) fn new(title: PCWSTR) -> Result<Self> {
        Self::with_size(title, 160, 160)
    }

    pub(crate) fn with_size(title: PCWSTR, width: i32, height: i32) -> Result<Self> {
        // Renderers in GPU tests start from a window, so WARP is loaded before their device.
        load_pinned_warp();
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
        background: Option<&rune_gpu::TextureView>,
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

    pub(crate) fn readback_texture(&self) -> rune_gpu::Texture {
        self.surface
            .device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some("terminal GPU readback fixture"),
                size: rune_gpu::Extent3d {
                    width: self.size.0,
                    height: self.size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: self.surface.format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC,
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
pub(crate) fn read_texture(
    renderer: &Renderer,
    source: &rune_gpu::Texture,
) -> Result<Vec<[u8; 4]>> {
    read_surface_texture(&renderer.surface, source)
}

pub(crate) fn read_surface_texture(
    surface: &crate::gpu_surface::GpuSurface,
    source: &rune_gpu::Texture,
) -> Result<Vec<[u8; 4]>> {
    use windows::{Win32::Foundation::E_FAIL, core::Error};
    let (width, height) = (source.width(), source.height());
    let stride = (width * 4).next_multiple_of(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = surface.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("terminal readback buffer"),
        size: u64::from(stride) * u64::from(height),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = surface.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        source.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        source.size(),
    );
    surface.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(rune_gpu::MapMode::Read, move |mapped| {
            let _ = tx.send(mapped);
        });
    surface
        .device
        .poll(rune_gpu::PollType::wait_indefinitely())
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
    if source.format() == rune_gpu::TextureFormat::Rgba8Unorm {
        for pixel in &mut pixels {
            pixel.swap(0, 2);
        }
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}
