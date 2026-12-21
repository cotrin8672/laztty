//! Publish DX12-rendered content as part of a DirectComposition transaction.

use rune_gpu::d3d11_interop::{
    D3d11Device, SharedFence, SharedRenderTarget, create_d3d11_device_for_luid,
    create_shared_fence, create_shared_render_target, d3d12_device_luid,
};
use rune_gpu::win_com::{D3D12_RESOURCE_STATE_COMMON, DxWrapper, ID3D12Device};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{E_FAIL, POINT},
        Graphics::{
            Direct3D11::{ID3D11DeviceContext4, ID3D11Fence, ID3D11Resource, ID3D11Texture2D},
            DirectComposition::{
                IDCompositionDevice, IDCompositionDevice2, IDCompositionSurface,
                IDCompositionSurfaceFactory, IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                },
                DXGI_ERROR_DEVICE_REMOVED, IDXGIDevice, IDXGISurface,
            },
        },
    },
    core::{Error, Interface, Result},
};

pub(super) struct CompositionSurfaces {
    foreground: Layer,
    background: Option<Layer>,
    bridge: Bridge,
    device: rune_gpu::Device,
    size: (u32, u32),
    attached: bool,
    copied: bool,
    ready_value: u64,
    release_value: u64,
}

impl CompositionSurfaces {
    pub(super) fn new(
        device: &rune_gpu::Device,
        compositor: &IDCompositionDevice,
        config: &rune_gpu::SurfaceConfiguration,
        layered: bool,
    ) -> Result<Self> {
        let bridge = Bridge::new(device, compositor)?;
        let foreground = Layer::new(device, &bridge, config)?;
        let background = layered
            .then(|| Layer::new(device, &bridge, config))
            .transpose()?;
        Ok(Self {
            foreground,
            background,
            bridge,
            device: device.clone(),
            size: (config.width, config.height),
            attached: false,
            copied: false,
            ready_value: 0,
            release_value: 0,
        })
    }

    pub(super) fn matches(&self, config: &rune_gpu::SurfaceConfiguration, layered: bool) -> bool {
        (config.width, config.height) == self.size && self.background.is_some() == layered
    }

    pub(super) fn foreground(&self) -> rune_gpu::Texture {
        self.foreground.texture.clone()
    }

    pub(super) fn background(&self) -> Option<rune_gpu::Texture> {
        self.background
            .as_ref()
            .map(|background| background.texture.clone())
    }

    /// Wait for the previous D3D11 copy before D3D12 renders into the shared targets.
    pub(super) fn wait_before_d3d12(&self, queue: &rune_gpu::Queue) -> Result<()> {
        if self.release_value == 0 {
            return Ok(());
        }
        queue
            .wait_d3d12_fence(&self.bridge.release.d3d12, self.release_value)
            .map_err(|_| device_lost())
    }

    /// Leave rendered shared textures in COMMON before D3D11 reads them.
    pub(super) fn transition_for_d3d11(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        background: bool,
    ) {
        encoder.transition_resources(
            std::iter::empty(),
            std::iter::once(rune_gpu::TextureTransition {
                texture: &self.foreground.texture,
                selector: None,
                state: rune_gpu::TextureUses::PRESENT,
            })
            .chain(background.then_some(()).into_iter().filter_map(|()| {
                self.background
                    .as_ref()
                    .map(|layer| rune_gpu::TextureTransition {
                        texture: &layer.texture,
                        selector: None,
                        state: rune_gpu::TextureUses::PRESENT,
                    })
            })),
        );
    }

    /// Signal D3D12 completion so D3D11 can copy the shared textures.
    pub(super) fn signal_after_d3d12(&mut self, queue: &rune_gpu::Queue) -> Result<u64> {
        self.ready_value += 1;
        queue
            .signal_d3d12_fence(&self.bridge.ready.d3d12, self.ready_value)
            .map_err(|_| device_lost())?;
        Ok(self.ready_value)
    }

    pub(super) fn stage(
        &mut self,
        foreground: &IDCompositionVisual,
        background: &IDCompositionVisual,
        paint_background: bool,
        ready_value: u64,
    ) -> Result<()> {
        self.copied = true;
        let release_value = self.release_value + 1;
        let result = (|| {
            self.bridge.wait_ready(ready_value)?;
            if paint_background {
                self.background
                    .as_ref()
                    .ok_or_else(|| failure("missing composition background"))?
                    .stage(&self.bridge)?;
            }
            self.foreground.stage(&self.bridge)?;
            if !self.attached {
                // SAFETY: These surfaces came from the same composition device.
                // Pending surface contents and SetContent take effect at Commit.
                unsafe {
                    foreground.SetContent(&self.foreground.surface)?;
                    if let Some(layer) = &self.background {
                        background.SetContent(&layer.surface)?;
                    }
                }
                self.attached = true;
            }
            Ok(())
        })();
        self.release_value = release_value;
        let signaled = self.bridge.signal_release(release_value);
        result.and(signaled)
    }
}

impl Drop for CompositionSurfaces {
    fn drop(&mut self) {
        if self.copied {
            // Wait only on replacement/teardown so shared textures outlive every
            // in-flight D3D11 copy as well as D3D12 render commands.
            let _ = self.bridge.wait_released(self.release_value);
            let poll = rune_gpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(2)),
            };
            let _ = self.device.poll(poll);
        }
    }
}

struct Bridge {
    d3d12: ID3D12Device,
    factory: IDCompositionSurfaceFactory,
    d3d11: D3d11Device,
    context: ID3D11DeviceContext4,
    ready: SharedFence,
    ready11: ID3D11Fence,
    release: SharedFence,
    release11: ID3D11Fence,
}

fn to_windows<T>(raw: *mut core::ffi::c_void) -> T
where
    T: Interface,
{
    // SAFETY: `raw` is one owned COM reference transferred from Rune's wrapper.
    unsafe { T::from_raw(raw) }
}

impl Bridge {
    fn new(device: &rune_gpu::Device, compositor: &IDCompositionDevice) -> Result<Self> {
        let (d3d12, luid) = d3d12_device_luid(device)
            .ok_or_else(|| Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED))?;
        let d3d11 = create_d3d11_device_for_luid(luid, false, false)
            .map_err(|message| failure(&message))?;
        let ready =
            create_shared_fence(&d3d12, &d3d11.device5).map_err(|message| failure(&message))?;
        let release =
            create_shared_fence(&d3d12, &d3d11.device5).map_err(|message| failure(&message))?;
        let context: ID3D11DeviceContext4 = to_windows(d3d11.context.clone().into_raw());
        let ready11: ID3D11Fence = to_windows(ready.d3d11.clone().into_raw());
        let release11: ID3D11Fence = to_windows(release.d3d11.clone().into_raw());
        let device11: windows::Win32::Graphics::Direct3D11::ID3D11Device =
            to_windows(d3d11.device.clone().into_raw());
        let dxgi: IDXGIDevice = device11.cast()?;
        let compositor: IDCompositionDevice2 = compositor.cast()?;
        // SAFETY: The DXGI device is backed by the D3D11 device opened on Rune's adapter.
        let factory = unsafe { compositor.CreateSurfaceFactory(&dxgi)? };
        drop(device11);
        Ok(Self {
            d3d12,
            factory,
            d3d11,
            context,
            ready,
            ready11,
            release,
            release11,
        })
    }

    fn wait_ready(&self, value: u64) -> Result<()> {
        // SAFETY: Both COM objects are live on this thread and share one adapter.
        unsafe { self.context.Wait(&self.ready11, value) }.map_err(|_| device_lost())
    }

    fn signal_release(&self, value: u64) -> Result<()> {
        // SAFETY: The fence was opened on this live D3D11 device.
        unsafe {
            self.context
                .Signal(&self.release11, value)
                .map_err(|_| device_lost())?;
            self.context.Flush();
        }
        Ok(())
    }

    fn wait_released(&self, value: u64) -> Result<()> {
        if value == 0 {
            return Ok(());
        }
        let start = Instant::now();
        loop {
            // SAFETY: `GetCompletedValue` is a read-only query on a live fence.
            if unsafe { self.release11.GetCompletedValue() } >= value {
                return Ok(());
            }
            if start.elapsed() >= Duration::from_secs(2) {
                return Err(failure("timed out waiting for composition copy"));
            }
            std::thread::yield_now();
        }
    }
}

struct Layer {
    texture: rune_gpu::Texture,
    d3d11: ID3D11Texture2D,
    surface: IDCompositionSurface,
}

impl Layer {
    fn new(
        device: &rune_gpu::Device,
        bridge: &Bridge,
        config: &rune_gpu::SurfaceConfiguration,
    ) -> Result<Self> {
        let (format, dxgi_format, rune_dxgi_format) = match config.format {
            rune_gpu::TextureFormat::Bgra8Unorm => (
                rune_gpu::TextureFormat::Bgra8Unorm,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                rune_gpu::win_com::DXGI_FORMAT_B8G8R8A8_UNORM,
            ),
            rune_gpu::TextureFormat::Rgba8Unorm => (
                rune_gpu::TextureFormat::Rgba8Unorm,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                rune_gpu::win_com::DXGI_FORMAT_R8G8B8A8_UNORM,
            ),
            _ => return Err(failure("unsupported composition surface format")),
        };
        // SAFETY: All dimensions and the premultiplied format match the texture below.
        let surface = unsafe {
            bridge.factory.CreateSurface(
                config.width,
                config.height,
                dxgi_format,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };
        let SharedRenderTarget {
            d3d12: resource,
            d3d11,
            ..
        } = create_shared_render_target(
            &bridge.d3d12,
            &bridge.d3d11.device1,
            (config.width, config.height),
            rune_dxgi_format,
        )
        .map_err(|message| failure(&message))?;
        let texture = device.texture_from_d3d12(
            resource,
            &rune_gpu::TextureDescriptor {
                label: Some("laztty composition raster"),
                size: rune_gpu::Extent3d {
                    width: config.width,
                    height: config.height,
                    depth_or_array_layers: 1,
                },
                dimension: rune_gpu::TextureDimension::D2,
                format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC
                    | rune_gpu::TextureUsages::COPY_DST,
                mip_level_count: 1,
                sample_count: 1,
                view_formats: &[],
            },
            D3D12_RESOURCE_STATE_COMMON,
        );
        let d3d11: ID3D11Texture2D = to_windows(d3d11.into_raw());
        Ok(Self {
            texture,
            d3d11,
            surface,
        })
    }

    fn stage(&self, bridge: &Bridge) -> Result<()> {
        let mut offset = POINT::default();
        // SAFETY: Request the full surface. DComp returns the destination
        // atlas location for those pixels, which can be shifted from (0, 0).
        let dxgi: IDXGISurface = unsafe { self.surface.BeginDraw(None, &mut offset)? };
        let drawing = Drawing(Some(&self.surface));
        let result = (|| {
            let destination: ID3D11Resource = dxgi.cast()?;
            let x = u32::try_from(offset.x).map_err(|_| failure("invalid composition atlas x"))?;
            let y = u32::try_from(offset.y).map_err(|_| failure("invalid composition atlas y"))?;
            // SAFETY: The shared texture is already readable by D3D11 and both
            // resources use the same format. The ready-fence wait precedes this copy.
            unsafe {
                bridge.context.CopySubresourceRegion(
                    &destination,
                    0,
                    x,
                    y,
                    0,
                    &self.d3d11,
                    0,
                    None,
                );
                bridge.context.Flush();
            }
            Ok(())
        })();
        drop(dxgi);
        result.and(drawing.end())
    }
}

struct Drawing<'a>(Option<&'a IDCompositionSurface>);

impl Drawing<'_> {
    fn end(mut self) -> Result<()> {
        // SAFETY: The guard is created only after a successful BeginDraw.
        unsafe { self.0.take().expect("active composition draw").EndDraw() }
    }
}

impl Drop for Drawing<'_> {
    fn drop(&mut self) {
        if let Some(surface) = self.0.take() {
            // SAFETY: End an outstanding BeginDraw on this surface.
            let _ = unsafe { surface.EndDraw() };
        }
    }
}

fn device_lost() -> Error {
    Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED)
}

fn failure(message: &str) -> Error {
    Error::new(E_FAIL, message)
}
