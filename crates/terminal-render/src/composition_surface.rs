//! Publish DX12-rendered content as part of a DirectComposition transaction.

use windows::{
    Win32::{
        Foundation::{E_FAIL, POINT},
        Graphics::{
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, ID3D11DeviceContext, ID3D11Resource},
            Direct3D11on12::{D3D11_RESOURCE_FLAGS, D3D11On12CreateDevice, ID3D11On12Device},
            Direct3D12::D3D12_RESOURCE_STATE_RENDER_TARGET,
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
    core::{Error, IUnknown, Interface, Result},
};

pub(super) struct CompositionSurfaces {
    foreground: Layer,
    background: Option<Layer>,
    bridge: Bridge,
    device: wgpu::Device,
    queue: wgpu::Queue,
    size: (u32, u32),
    attached: bool,
    copied: bool,
}

impl CompositionSurfaces {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        compositor: &IDCompositionDevice,
        config: &wgpu::SurfaceConfiguration,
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
            queue: queue.clone(),
            size: (config.width, config.height),
            attached: false,
            copied: false,
        })
    }

    pub(super) fn matches(&self, config: &wgpu::SurfaceConfiguration, layered: bool) -> bool {
        (config.width, config.height) == self.size && self.background.is_some() == layered
    }

    pub(super) fn foreground(&self) -> wgpu::Texture {
        self.foreground.texture.clone()
    }

    pub(super) fn background(&self) -> Option<wgpu::Texture> {
        self.background
            .as_ref()
            .map(|background| background.texture.clone())
    }

    pub(super) fn stage(
        &mut self,
        foreground: &IDCompositionVisual,
        background: &IDCompositionVisual,
        paint_background: bool,
    ) -> Result<()> {
        self.copied = true;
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
    }
}

impl Drop for CompositionSurfaces {
    fn drop(&mut self) {
        if self.copied {
            // Wait only on replacement/teardown. The wrapped textures must
            // outlive external 11on12 copies as well as wgpu render commands.
            // An empty submission signals wgpu's fence after the flushed copy.
            let index = self.queue.submit([]);
            let _ = self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            });
        }
    }
}

struct Bridge {
    factory: IDCompositionSurfaceFactory,
    context: ID3D11DeviceContext,
    on12: ID3D11On12Device,
}

impl Bridge {
    fn new(device: &wgpu::Device, compositor: &IDCompositionDevice) -> Result<Self> {
        // SAFETY: Only the forced DX12 backend reaches here, and the borrowed
        // device guard outlives creation of the 11on12 device on this queue.
        let dx12 = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or_else(|| Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED))?;
        let queue: IUnknown = dx12.raw_queue().cast()?;
        let mut device11 = None;
        let mut context = None;
        // SAFETY: The live device and queue belong to the same adapter. COM
        // initializes both out-parameters on success.
        unsafe {
            D3D11On12CreateDevice(
                dx12.raw_device(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
                None,
                Some(&[Some(queue)]),
                0,
                Some(&mut device11),
                Some(&mut context),
                None,
            )?;
        }
        let device11 = device11.ok_or_else(|| failure("missing D3D11On12 device"))?;
        let context = context.ok_or_else(|| failure("missing D3D11On12 immediate context"))?;
        let on12 = device11.cast()?;
        let dxgi: IDXGIDevice = device11.cast()?;
        let compositor: IDCompositionDevice2 = compositor.cast()?;
        // SAFETY: The DXGI device is backed by the renderer's DX12 queue.
        let factory = unsafe { compositor.CreateSurfaceFactory(&dxgi)? };
        Ok(Self {
            factory,
            context,
            on12,
        })
    }
}

struct Layer {
    source: [Option<ID3D11Resource>; 1],
    texture: wgpu::Texture,
    surface: IDCompositionSurface,
}

impl Layer {
    fn new(
        device: &wgpu::Device,
        bridge: &Bridge,
        config: &wgpu::SurfaceConfiguration,
    ) -> Result<Self> {
        let format = match config.format {
            wgpu::TextureFormat::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
            wgpu::TextureFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
            _ => return Err(failure("unsupported composition surface format")),
        };
        // SAFETY: All dimensions and the premultiplied format match the texture below.
        let surface = unsafe {
            bridge.factory.CreateSurface(
                config.width,
                config.height,
                format,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("laztty composition raster"),
            size: wgpu::Extent3d {
                width: config.width,
                height: config.height,
                depth_or_array_layers: 1,
            },
            dimension: wgpu::TextureDimension::D2,
            format: config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            mip_level_count: 1,
            sample_count: 1,
            view_formats: &[],
        });
        let wrapped = {
            // SAFETY: The texture is a live DX12 resource. The render pass
            // leaves it in RENDER_TARGET state, which 11on12 restores after
            // copying. Both APIs submit to the same queue.
            let dx12 = unsafe { texture.as_hal::<wgpu::hal::api::Dx12>() }
                .ok_or_else(|| Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED))?;
            let mut wrapped = None;
            // SAFETY: `bridge.on12` and `dx12.raw_resource()` belong to the same live D3D12 device.
            unsafe {
                bridge.on12.CreateWrappedResource(
                    dx12.raw_resource(),
                    &D3D11_RESOURCE_FLAGS::default(),
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    &mut wrapped,
                )?;
            }
            wrapped.ok_or_else(|| failure("missing wrapped composition raster"))?
        };
        Ok(Self {
            source: [Some(wrapped)],
            texture,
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
            let source = self.source[0].as_ref().expect("wrapped 11on12 source");
            // SAFETY: The source render has already been submitted and both
            // resources share the queue and format. Copy every pixel in the
            // BeginDraw region and flush before EndDraw.
            unsafe {
                bridge.on12.AcquireWrappedResources(&self.source);
                bridge
                    .context
                    .CopySubresourceRegion(&destination, 0, x, y, 0, source, 0, None);
                bridge.on12.ReleaseWrappedResources(&self.source);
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

fn failure(message: &str) -> Error {
    Error::new(E_FAIL, message)
}
