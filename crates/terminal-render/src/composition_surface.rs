//! Publish DX12-rendered content as part of a DirectComposition transaction.

use rune_gpu::d3d11_interop::{
    D3d11Device, SharedFence, SharedRenderTarget, create_d3d11_device_for_luid,
    create_shared_fence, create_shared_render_target, d3d12_device_luid,
};
use rune_gpu::win_com::{D3D12_RESOURCE_STATE_COMMON, DxWrapper, ID3D12Device};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};
mod bgra;
pub(crate) use bgra::{BgraSource, BgraSurface};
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
    size: (u32, u32),
    attached: bool,
    copied: bool,
    ready_value: u64,
    release_value: u64,
}

impl CompositionSurfaces {
    pub(super) fn new(
        device: &rune_gpu::Device,
        drawing: Rc<SurfaceDevice>,
        config: &rune_gpu::SurfaceConfiguration,
        layered: bool,
    ) -> Result<Self> {
        let bridge = Bridge::new(drawing)?;
        let foreground = Layer::new(device, &bridge, config)?;
        let background = layered
            .then(|| Layer::new(device, &bridge, config))
            .transpose()?;
        Ok(Self {
            foreground,
            background,
            bridge,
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
        #[cfg(test)]
        crate::gpu_surface::record_present_order("wait");
        queue
            .wait_d3d12_fence(&self.bridge.release.d3d12, self.release_value)
            .map_err(|_| {
                self.bridge
                    .removed_or_failure("failed waiting for composition release fence")
            })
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
        let value = self.ready_value + 1;
        #[cfg(test)]
        crate::gpu_surface::record_present_order("ready");
        queue
            .signal_d3d12_fence(&self.bridge.ready.d3d12, value)
            .map_err(|_| device_lost())?;
        self.ready_value = value;
        Ok(value)
    }

    #[cfg(test)]
    pub(super) fn wait_released(&self) -> Result<()> {
        self.bridge.wait_released(self.release_value)
    }

    #[cfg(test)]
    pub(super) fn test_release_fence(&self) -> rune_gpu::win_com::ID3D12Fence {
        self.bridge.release.d3d12.clone()
    }

    #[cfg(test)]
    pub(super) fn test_ready_fence(&self) -> rune_gpu::win_com::ID3D12Fence {
        self.bridge.ready.d3d12.clone()
    }

    #[cfg(test)]
    pub(super) fn set_test_release_value(&mut self, value: u64) {
        self.release_value = value;
    }

    #[cfg(test)]
    pub(super) fn read_shared_pixels(&self, background: bool) -> Result<Vec<[u8; 4]>> {
        use windows::Win32::Graphics::{
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            },
            Dxgi::Common::DXGI_SAMPLE_DESC,
        };
        let layer = if background {
            self.background
                .as_ref()
                .ok_or_else(|| failure("missing composition background"))?
        } else {
            &self.foreground
        };
        let (width, height) = (layer.texture.width(), layer.texture.height());
        let format = if layer.texture.format() == rune_gpu::TextureFormat::Bgra8Unorm {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        };
        let device = self.bridge.device11.clone();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        // SAFETY: `desc` describes a staging texture and `staging` receives an owned COM pointer.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        let staging = staging.ok_or_else(|| failure("missing D3D11 staging texture"))?;
        let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is live and `Map` blocks until the copy completes.
        unsafe {
            self.bridge.context.CopyResource(&staging, &layer.d3d11);
            self.bridge
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut pixels = Vec::with_capacity((width * height) as usize);
            for y in 0..height {
                let row = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add((y * mapped.RowPitch) as usize),
                    (width * 4) as usize,
                );
                pixels.extend(row.as_chunks::<4>().0.iter().copied());
            }
            self.bridge.context.Unmap(&staging, 0);
            drop(staging);
            if layer.texture.format() == rune_gpu::TextureFormat::Rgba8Unorm {
                for pixel in &mut pixels {
                    pixel.swap(0, 2);
                }
            }
            Ok(pixels)
        }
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
        let signaled = self.bridge.signal_release(release_value);
        if signaled.is_ok() {
            self.release_value = release_value;
        }
        // A release-signal failure invalidates the shared targets for reuse even
        // when staging also reported an error, so recovery must see it.
        signaled.and(result)
    }
}

impl Drop for CompositionSurfaces {
    fn drop(&mut self) {
        if self.copied {
            // Wait only on replacement/teardown so shared textures outlive every
            // in-flight D3D11 copy as well as D3D12 render commands.
            // Best effort for teardown: wait until the copy completed or the D3D11
            // device is confirmed removed. The shared textures keep both D3D12 and
            // D3D11 references until this wait returns.
            let _ = self.bridge.wait_released(self.release_value);
        }
    }
}

/// One D3D11 context on Rune's adapter serves both terminal and browser
/// surfaces. Keep synchronization fences scoped to each terminal raster.
pub(crate) struct SurfaceDevice {
    d3d12: ID3D12Device,
    factory: IDCompositionSurfaceFactory,
    d3d11: D3d11Device,
    device11: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: ID3D11DeviceContext4,
}

struct Bridge {
    drawing: Rc<SurfaceDevice>,
    ready: SharedFence,
    ready11: ID3D11Fence,
    release: SharedFence,
    release11: ID3D11Fence,
}

impl std::ops::Deref for Bridge {
    type Target = SurfaceDevice;
    fn deref(&self) -> &Self::Target {
        &self.drawing
    }
}

/// Adopt an owned COM reference produced by a Rune COM wrapper.
///
/// # Safety
/// `raw` must be a non-null owned COM interface pointer matching `T::Vtbl`,
/// with the ownership transferred from the Rune wrapper to the returned `T`.
unsafe fn to_windows<T: Interface>(raw: *mut core::ffi::c_void) -> T {
    debug_assert!(!raw.is_null());
    // SAFETY: the caller guarantees a matching owned COM reference.
    unsafe { T::from_raw(raw) }
}

impl SurfaceDevice {
    pub(crate) fn new(device: &rune_gpu::Device, compositor: &IDCompositionDevice) -> Result<Self> {
        let (d3d12, luid) = d3d12_device_luid(device)
            .ok_or_else(|| Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED))?;
        let d3d11 = create_d3d11_device_for_luid(luid, false, false).map_err(|message| {
            if d3d12_removed(&d3d12) {
                device_lost()
            } else {
                failure(&message)
            }
        })?;
        // SAFETY: each clone/into_raw pair yields one owned COM reference from Rune's wrapper.
        let (context, device11) = unsafe {
            (
                to_windows::<ID3D11DeviceContext4>(d3d11.context.clone().into_raw()),
                to_windows::<windows::Win32::Graphics::Direct3D11::ID3D11Device>(
                    d3d11.device.clone().into_raw(),
                ),
            )
        };
        let dxgi: IDXGIDevice = device11.cast()?;
        let compositor: IDCompositionDevice2 = compositor.cast()?;
        // SAFETY: The DXGI device is backed by the D3D11 device opened on Rune's adapter.
        let factory = unsafe { compositor.CreateSurfaceFactory(&dxgi)? };
        Ok(Self {
            d3d12,
            factory,
            d3d11,
            device11,
            context,
        })
    }
}

impl Bridge {
    fn new(drawing: Rc<SurfaceDevice>) -> Result<Self> {
        let fence = || {
            create_shared_fence(&drawing.d3d12, &drawing.d3d11.device5).map_err(|message| {
                if d3d12_removed(&drawing.d3d12) || d3d11_removed(&drawing.d3d11) {
                    device_lost()
                } else {
                    failure(&message)
                }
            })
        };
        let ready = fence()?;
        let release = fence()?;
        // SAFETY: transfer one owned D3D11 fence reference per Rune clone.
        let (ready11, release11) = unsafe {
            (
                to_windows(ready.d3d11.clone().into_raw()),
                to_windows(release.d3d11.clone().into_raw()),
            )
        };
        Ok(Self {
            drawing,
            ready,
            ready11,
            release,
            release11,
        })
    }

    fn wait_ready(&self, value: u64) -> Result<()> {
        // SAFETY: Both COM objects are live on this thread and share one adapter.
        unsafe { self.context.Wait(&self.ready11, value) }
            .map_err(|_| self.removed_or_failure("failed waiting for composition ready fence"))
    }

    fn signal_release(&self, value: u64) -> Result<()> {
        // SAFETY: The fence was opened on this live D3D11 device.
        let signaled = unsafe { self.context.Signal(&self.release11, value) };
        // SAFETY: flushing submits any already-recorded copy even when Signal failed.
        unsafe { self.context.Flush() };
        if signaled.is_err() {
            // A failed fence signal cannot be waited on. If the device is still
            // alive, wait for the copy through an independent D3D11 query before
            // letting the shared textures be released for recovery.
            let _ = self.wait_idle();
            return Err(device_lost());
        }
        Ok(())
    }

    fn wait_released(&self, value: u64) -> Result<()> {
        if value == 0 {
            return Ok(());
        }
        use windows::Win32::{
            Foundation::{CloseHandle, WAIT_FAILED},
            System::Threading::{CreateEventW, WaitForSingleObject},
        };
        // SAFETY: creates an owned auto-reset Win32 event with no shared name.
        let event = unsafe { CreateEventW(None, false, false, None)? };
        let result = (|| {
            // SAFETY: `event` is live and `release11` is a live shared fence.
            if unsafe { self.release11.SetEventOnCompletion(value, event) }.is_err() {
                return Err(self.removed_or_failure("failed to watch composition release fence"));
            }
            let start = Instant::now();
            loop {
                // SAFETY: `GetCompletedValue` is a read-only query on a live fence.
                let completed = unsafe { self.release11.GetCompletedValue() };
                if completed == u64::MAX {
                    return Err(device_lost());
                }
                if completed >= value {
                    return Ok(());
                }
                if self.removed() {
                    return Err(device_lost());
                }
                if start.elapsed() >= Duration::from_secs(5) {
                    return Err(failure("timed out waiting for composition copy"));
                }
                // SAFETY: `event` is live; a 5 ms slice bounds removal detection latency.
                let wait = unsafe { WaitForSingleObject(event, 5) };
                if wait == WAIT_FAILED {
                    return Err(failure("failed waiting for composition copy"));
                }
            }
        })();
        // The kernel keeps its own reference to the event object, so closing the
        // handle is safe even while a SetEventOnCompletion registration is pending.
        // SAFETY: `event` was created above and is released exactly once here.
        let _ = unsafe { CloseHandle(event) };
        result
    }

    fn removed(&self) -> bool {
        d3d11_removed(&self.d3d11) || d3d12_removed(&self.d3d12)
    }

    fn removed_or_failure(&self, message: &str) -> Error {
        if self.removed() {
            device_lost()
        } else {
            failure(message)
        }
    }

    fn wait_idle(&self) -> Result<()> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Query,
        };
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        // SAFETY: `desc` is a valid event query description and `query` receives an owned COM pointer.
        unsafe { self.device11.CreateQuery(&desc, Some(&mut query))? };
        let query: ID3D11Query = query.ok_or_else(|| failure("missing D3D11 completion query"))?;
        // SAFETY: all objects are live and `GetData` polls a completion event after `End` and `Flush`.
        unsafe {
            self.context.End(&query);
            self.context.Flush();
            let mut done = 0_u32;
            let start = Instant::now();
            loop {
                let ready = self
                    .context
                    .GetData(
                        &query,
                        Some(&mut done as *mut _ as *mut core::ffi::c_void),
                        size_of::<u32>() as u32,
                        0,
                    )
                    .is_ok()
                    && done != 0;
                if ready {
                    return Ok(());
                }
                if self.removed() {
                    return Err(device_lost());
                }
                if start.elapsed() >= Duration::from_secs(5) {
                    return Err(failure("timed out waiting for D3D11 copy completion"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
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
        .map_err(|message| {
            if d3d12_removed(&bridge.d3d12) || d3d11_removed(&bridge.d3d11) {
                device_lost()
            } else {
                failure(&message)
            }
        })?;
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
        // SAFETY: `into_raw` transfers the owned D3D11 texture reference from Rune's wrapper.
        let d3d11: ID3D11Texture2D = unsafe { to_windows(d3d11.into_raw()) };
        Ok(Self {
            texture,
            d3d11,
            surface,
        })
    }

    fn stage(&self, bridge: &Bridge) -> Result<()> {
        draw(&self.surface, |destination, offset| {
            let x = u32::try_from(offset.x).map_err(|_| failure("invalid composition atlas x"))?;
            let y = u32::try_from(offset.y).map_err(|_| failure("invalid composition atlas y"))?;
            // SAFETY: The shared texture is already readable by D3D11 and both
            // resources use the same format. The ready-fence wait precedes this copy.
            unsafe {
                bridge
                    .context
                    .CopySubresourceRegion(destination, 0, x, y, 0, &self.d3d11, 0, None);
                bridge.context.Flush();
            }
            Ok(())
        })
    }
}

fn draw(
    surface: &IDCompositionSurface,
    upload: impl FnOnce(&ID3D11Resource, POINT) -> Result<()>,
) -> Result<()> {
    let mut offset = POINT::default();
    // SAFETY: Request the full surface. DComp returns the destination
    // atlas location for those pixels, which can be shifted from (0, 0).
    let dxgi: IDXGISurface = unsafe { surface.BeginDraw(None, &mut offset)? };
    let drawing = Drawing(Some(surface));
    let result = dxgi
        .cast()
        .and_then(|destination| upload(&destination, offset));
    drop(dxgi);
    result.and(drawing.end())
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

fn d3d12_removed(device: &ID3D12Device) -> bool {
    // SAFETY: status query on a live D3D12 device.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

fn d3d11_removed(device: &D3d11Device) -> bool {
    // SAFETY: status query on a live D3D11 device.
    unsafe { device.device.GetDeviceRemovedReason() }.is_err()
}

fn device_lost() -> Error {
    Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED)
}

fn failure(message: &str) -> Error {
    Error::new(E_FAIL, message)
}
