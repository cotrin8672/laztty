//! DX12 device/adapter initialization and per-visual swapchain configuration.

use super::{RenderTarget, composition::Composition};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_OUTOFMEMORY},
        Graphics::{DirectComposition::IDCompositionVisual, Dxgi::DXGI_ERROR_DEVICE_REMOVED},
    },
    core::{Error, HRESULT, Interface, Result},
};

pub(super) type PendingError = Arc<Mutex<Option<(HRESULT, String)>>>;

pub(super) struct Swapchain {
    pub(super) surface: Option<wgpu::Surface<'static>>,
    warp_raster: Option<wgpu::Texture>,
    visual: IDCompositionVisual,
    pub(super) reconfigure: bool,
    pub(super) needs_paint: bool,
}

impl Swapchain {
    pub(super) fn new(instance: &wgpu::Instance, visual: &IDCompositionVisual) -> Result<Self> {
        Ok(Self {
            surface: Some(create_surface(instance, visual)?),
            warp_raster: None,
            visual: visual.clone(),
            reconfigure: true,
            needs_paint: true,
        })
    }

    pub(super) fn configure(
        &mut self,
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<()> {
        // wgpu-hal sets the visual's content while configuring a DXGI swapchain.
        self.reconfigure = true;
        composition.dirty.set(true);
        let surface = self.surface.as_ref().ok_or_else(device_lost)?;
        self.warp_raster = None;
        self.warp_raster = configure(surface, device, config)?;
        self.reconfigure = false;
        self.needs_paint = true;
        Ok(())
    }

    pub(super) fn acquire(
        &mut self,
        instance: &wgpu::Instance,
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<Option<RenderTarget>> {
        if self.reconfigure {
            self.configure(device, config, composition)?;
        }
        for attempt in 0..2 {
            let surface = self.surface.as_ref().ok_or_else(device_lost)?;
            let frame = match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame) => frame,
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                    self.reconfigure = true;
                    frame
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Outdated if attempt == 0 => {
                    self.configure(device, config, composition)?;
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Lost if attempt == 0 => {
                    self.surface.take();
                    self.surface = Some(create_surface(instance, &self.visual)?);
                    self.configure(device, config, composition)?;
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Lost => return Err(device_lost()),
                wgpu::CurrentSurfaceTexture::Outdated => {
                    self.reconfigure = true;
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    return Err(failure("DX12 surface acquisition validation failed"));
                }
            };
            return Ok(Some(RenderTarget::Swapchain(
                frame,
                self.warp_raster.clone(),
            )));
        }
        Ok(None)
    }
}

pub(super) struct Resources {
    pub(super) foreground: Swapchain,
    pub(super) instance: wgpu::Instance,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) lost: Arc<AtomicBool>,
    pub(super) fault: PendingError,
}

impl Resources {
    pub(super) fn new(
        composition: &Composition,
        width: u32,
        height: u32,
        force_fallback_adapter: bool,
    ) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(descriptor);
        let mut foreground = Swapchain::new(&instance, &composition.foreground)?;
        let surface = foreground.surface.as_ref().expect("new foreground surface");
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter,
            compatible_surface: Some(surface),
            ..Default::default()
        };
        let adapter = pollster::block_on(instance.request_adapter(&options))
            .or_else(|_| {
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    force_fallback_adapter: true,
                    ..options
                }))
            })
            .map_err(|error| failure(format!("DX12 adapter: {error}")))?;
        let capabilities = surface.get_capabilities(&adapter);
        if !capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            return Err(failure(
                "DX12 composition surface lacks premultiplied alpha",
            ));
        }
        // The terminal's RGB values are already display encoded. An unorm target
        // preserves them instead of applying an additional sRGB conversion.
        let format = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ]
        .into_iter()
        .find(|format| capabilities.formats.contains(format))
        .ok_or_else(|| failure("DX12 composition surface has no 8-bit unorm format"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("laztty DX12"),
            // Let Rune use its bundled DXBC when the adapter supports it.
            required_features: adapter.features() & wgpu::Features::PASSTHROUGH_SHADERS,
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                ..Default::default()
            },
            memory_hints: wgpu::MemoryHints::Performance,
            ..Default::default()
        }))
        .map_err(|error| failure(format!("DX12 device: {error}")))?;
        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| on_lost.store(true, Ordering::Release));
        let fault = Arc::new(Mutex::new(None));
        let on_error = Arc::clone(&fault);
        device.on_uncaptured_error(Arc::new(move |error| {
            let code = if matches!(error, wgpu::Error::OutOfMemory { .. }) {
                E_OUTOFMEMORY
            } else {
                E_FAIL
            };
            // Surface errors must reach the host's recovery path, rather than
            // wgpu's default uncaptured-error panic on the window thread.
            // A failed shader also invalidates dependent pipelines. Keep the
            // originating diagnostic until the host has had a chance to read it.
            on_error
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_with(|| (code, format!("wgpu DX12: {error}")));
        }));
        let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            usage |= wgpu::TextureUsages::COPY_DST;
        }
        let config = wgpu::SurfaceConfiguration {
            usage,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: 1,
            view_formats: vec![],
        };
        foreground.configure(&device, &config, composition)?;
        Ok(Self {
            foreground,
            instance,
            adapter,
            device,
            queue,
            config,
            lost,
            fault,
        })
    }
}

fn create_surface(
    instance: &wgpu::Instance,
    visual: &IDCompositionVisual,
) -> Result<wgpu::Surface<'static>> {
    // SAFETY: `visual` is a live `IDCompositionVisual`; wgpu retains a COM reference and our target/root outlive the surface.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(
            visual.as_raw(),
        ))
    }
    .map_err(|error| failure(format!("DX12 composition surface: {error}")))
}

fn configure(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) -> Result<Option<wgpu::Texture>> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    surface.configure(device, config);
    let raster = config
        .usage
        .contains(wgpu::TextureUsages::COPY_DST)
        .then(|| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("WARP terminal raster"),
                size: wgpu::Extent3d {
                    width: config.width,
                    height: config.height,
                    depth_or_array_layers: 1,
                },
                format: config.format,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        });
    let errors = [
        pollster::block_on(memory.pop()),
        pollster::block_on(internal.pop()),
        pollster::block_on(validation.pop()),
    ];
    if let Some(error) = errors.into_iter().flatten().next() {
        let code = if matches!(error, wgpu::Error::OutOfMemory { .. }) {
            E_OUTOFMEMORY
        } else {
            E_FAIL
        };
        return Err(Error::new(
            code,
            format!("DX12 swapchain configuration: {error}"),
        ));
    }
    Ok(raster)
}

pub(super) fn failure(message: impl Into<String>) -> Error {
    Error::new(E_FAIL, message.into())
}

pub(super) fn device_lost() -> Error {
    Error::new(
        DXGI_ERROR_DEVICE_REMOVED,
        "wgpu DX12 device or surface lost",
    )
}
