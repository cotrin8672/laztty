use windows::{
    Win32::{
        Foundation::{D2DERR_RECREATE_TARGET, HWND},
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{Interface, Result},
};

/// Keep the composition target alive independently of replaceable GPU resources.
pub(crate) struct Tree {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
}

impl Tree {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice(None)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root = device.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
            })
        }
    }
}

pub(crate) struct Surface {
    chain: IDXGISwapChain1,
    hardware_driver: bool,
    pub target: ID2D1DeviceContext,
    pub brush: ID2D1SolidColorBrush,
}

pub(crate) fn device_lost(err: &windows::core::Error) -> bool {
    matches!(
        err.code(),
        D2DERR_RECREATE_TARGET | DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
    )
}

impl Surface {
    pub fn new(
        factory: &ID2D1Factory1,
        write: &IDWriteFactory,
        tree: &Tree,
        size: D2D_SIZE_U,
    ) -> Result<Self> {
        unsafe {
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
            let hardware_driver = create(D3D_DRIVER_TYPE_HARDWARE).is_ok();
            if !hardware_driver {
                create(D3D_DRIVER_TYPE_WARP)?;
            }
            let d3d = d3d.unwrap();
            let dxgi: IDXGIDevice = d3d.cast()?;
            dxgi.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1)?;
            let dxgi_factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let chain = dxgi_factory.CreateSwapChainForComposition(
                &d3d,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: size.width,
                    Height: size.height,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                },
                None,
            )?;
            let target = factory
                .CreateDevice(&dxgi)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            target.SetDpi(96., 96.);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            // Preserve linear coverage on the premultiplied backdrop. Applying the
            // desktop ClearType gamma here makes white text visibly heavier.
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
            let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            let surface = Self {
                chain,
                hardware_driver,
                target,
                brush,
            };
            surface.bind_buffer()?;
            tree.root.SetContent(&surface.chain)?;
            tree.device.Commit()?;
            Ok(surface)
        }
    }

    pub fn adapter_info(&self) -> Result<String> {
        unsafe {
            let device: IDXGIDevice = self.chain.GetDevice()?;
            let adapter: IDXGIAdapter1 = device.GetAdapter()?.cast()?;
            let desc = adapter.GetDesc1()?;
            let name_end = desc
                .Description
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..name_end]);
            let driver = if self.hardware_driver {
                "D3D11 hardware"
            } else {
                "D3D11 WARP"
            };
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            Ok(format!(
                "{name}; PCI {:04x}:{:04x}; {driver}; DXGI software={software}",
                desc.VendorId, desc.DeviceId
            ))
        }
    }

    fn bind_buffer(&self) -> Result<()> {
        unsafe {
            let buffer: IDXGISurface = self.chain.GetBuffer(0)?;
            let bitmap = self.target.CreateBitmapFromDxgiSurface(
                &buffer,
                Some(&D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                }),
            )?;
            self.target.SetTarget(&bitmap);
            Ok(())
        }
    }

    pub fn resize(&self, size: D2D_SIZE_U) -> Result<()> {
        unsafe {
            self.target.SetTarget(None);
            self.chain.ResizeBuffers(
                0,
                size.width,
                size.height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            self.bind_buffer()
        }
    }

    pub fn present(&self) -> Result<()> {
        // DWM composites this flip chain. Let it replace superseded frames
        // from a burst instead of keeping each on screen for a refresh.
        unsafe { self.chain.Present(0, DXGI_PRESENT(0)).ok() }
    }
}
