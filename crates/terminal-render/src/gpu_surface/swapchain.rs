//! DX12 device/adapter initialization and per-visual swapchain configuration.

use super::{RenderTarget, composition::Composition};
use crate::run_blocking;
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
    pub(super) surface: Option<rune_gpu::Surface<'static>>,
    warp_raster: Option<rune_gpu::Texture>,
    visual: IDCompositionVisual,
    pub(super) reconfigure: bool,
    pub(super) needs_paint: bool,
}

impl Swapchain {
    pub(super) fn new(instance: &rune_gpu::Instance, visual: &IDCompositionVisual) -> Result<Self> {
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
        device: &rune_gpu::Device,
        config: &rune_gpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<()> {
        // Rune sets the visual's content while configuring a DXGI swapchain.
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
        instance: &rune_gpu::Instance,
        device: &rune_gpu::Device,
        config: &rune_gpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<Option<RenderTarget>> {
        if self.reconfigure {
            self.configure(device, config, composition)?;
        }
        for attempt in 0..2 {
            let surface = self.surface.as_ref().ok_or_else(device_lost)?;
            let frame = match surface.get_current_texture() {
                rune_gpu::CurrentSurfaceTexture::Success(frame) => frame,
                rune_gpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                    self.reconfigure = true;
                    frame
                }
                rune_gpu::CurrentSurfaceTexture::Timeout
                | rune_gpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(None);
                }
                rune_gpu::CurrentSurfaceTexture::Outdated if attempt == 0 => {
                    self.configure(device, config, composition)?;
                    continue;
                }
                rune_gpu::CurrentSurfaceTexture::Lost if attempt == 0 => {
                    self.surface.take();
                    self.surface = Some(create_surface(instance, &self.visual)?);
                    self.configure(device, config, composition)?;
                    continue;
                }
                rune_gpu::CurrentSurfaceTexture::Lost => return Err(device_lost()),
                rune_gpu::CurrentSurfaceTexture::Outdated => {
                    self.reconfigure = true;
                    return Ok(None);
                }
                rune_gpu::CurrentSurfaceTexture::Validation => {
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
    pub(super) instance: rune_gpu::Instance,
    pub(super) adapter: rune_gpu::Adapter,
    pub(super) device: rune_gpu::Device,
    pub(super) queue: rune_gpu::Queue,
    pub(super) config: rune_gpu::SurfaceConfiguration,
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
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::DX12;
        let instance = rune_gpu::Instance::new(descriptor);
        let mut foreground = Swapchain::new(&instance, &composition.foreground)?;
        let surface = foreground.surface.as_ref().expect("new foreground surface");
        let options = rune_gpu::RequestAdapterOptions {
            power_preference: rune_gpu::PowerPreference::HighPerformance,
            force_fallback_adapter,
            compatible_surface: Some(surface),
            ..Default::default()
        };
        let adapter = run_blocking(instance.request_adapter(&options))
            .or_else(|_| {
                run_blocking(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
                    force_fallback_adapter: true,
                    ..options
                }))
            })
            .map_err(|error| failure(format!("DX12 adapter: {error}")))?;
        let capabilities = surface.get_capabilities(&adapter);
        if !capabilities
            .alpha_modes
            .contains(&rune_gpu::CompositeAlphaMode::PreMultiplied)
        {
            return Err(failure(
                "DX12 composition surface lacks premultiplied alpha",
            ));
        }
        // The terminal's RGB values are already display encoded. An unorm target
        // preserves them instead of applying an additional sRGB conversion.
        let format = [
            rune_gpu::TextureFormat::Bgra8Unorm,
            rune_gpu::TextureFormat::Rgba8Unorm,
        ]
        .into_iter()
        .find(|format| capabilities.formats.contains(format))
        .ok_or_else(|| failure("DX12 composition surface has no 8-bit unorm format"))?;
        let (device, queue) = run_blocking(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("laztty DX12"),
            required_limits: rune_gpu::Limits {
                max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                ..Default::default()
            },
            memory_hints: rune_gpu::MemoryHints::Performance,
            ..Default::default()
        }))
        .map_err(|error| failure(format!("DX12 device: {error}")))?;
        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| on_lost.store(true, Ordering::Release));
        let fault = Arc::new(Mutex::new(None));
        let on_error = Arc::clone(&fault);
        device.on_uncaptured_error(Arc::new(move |error| {
            let code = if matches!(error, rune_gpu::Error::OutOfMemory { .. }) {
                E_OUTOFMEMORY
            } else {
                E_FAIL
            };
            // Surface errors must reach the host's recovery path, rather than
            // Rune's default uncaptured-error panic on the window thread.
            // A failed shader also invalidates dependent pipelines. Keep the
            // originating diagnostic until the host has had a chance to read it.
            on_error
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_with(|| (code, format!("rune-gpu DX12: {error}")));
        }));
        let mut usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
        if adapter.get_info().device_type == rune_gpu::DeviceType::Cpu {
            usage |= rune_gpu::TextureUsages::COPY_DST;
        }
        let config = rune_gpu::SurfaceConfiguration {
            usage,
            format,
            color_space: rune_gpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
            present_mode: rune_gpu::PresentMode::AutoNoVsync,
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
    instance: &rune_gpu::Instance,
    visual: &IDCompositionVisual,
) -> Result<rune_gpu::Surface<'static>> {
    // SAFETY: `visual` is a live `IDCompositionVisual`; Rune retains a COM reference and our target/root outlive the surface.
    unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(
            visual.as_raw(),
        ))
    }
    .map_err(|error| failure(format!("DX12 composition surface: {error}")))
}

fn configure(
    surface: &rune_gpu::Surface<'_>,
    device: &rune_gpu::Device,
    config: &rune_gpu::SurfaceConfiguration,
) -> Result<Option<rune_gpu::Texture>> {
    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(rune_gpu::ErrorFilter::OutOfMemory);
    surface.configure(device, config);
    let raster = config
        .usage
        .contains(rune_gpu::TextureUsages::COPY_DST)
        .then(|| {
            device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("WARP terminal raster"),
                size: rune_gpu::Extent3d {
                    width: config.width,
                    height: config.height,
                    depth_or_array_layers: 1,
                },
                format: config.format,
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        });
    let errors = [
        run_blocking(memory.pop()),
        run_blocking(internal.pop()),
        run_blocking(validation.pop()),
    ];
    if let Some(error) = errors.into_iter().flatten().next() {
        let code = if matches!(error, rune_gpu::Error::OutOfMemory { .. }) {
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
        "rune-gpu DX12 device or surface lost",
    )
}
