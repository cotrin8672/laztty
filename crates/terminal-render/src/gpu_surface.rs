//! DX12 swapchain attached to the terminal's own premultiplied composition visual.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use windows::{
    Win32::{
        Foundation::{E_FAIL, E_OUTOFMEMORY, HWND},
        Graphics::{DirectComposition::*, Dxgi::DXGI_ERROR_DEVICE_REMOVED},
    },
    core::{Error, HRESULT, Interface, Result},
};

type PendingError = Arc<Mutex<Option<(HRESULT, String)>>>;

struct Composition {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual,
}

impl Composition {
    fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let visual = device.CreateVisual()?;
            target.SetRoot(&visual)?;
            Ok(Self {
                device,
                _target: target,
                visual,
            })
        }
    }

    fn commit(&self) -> Result<()> {
        unsafe { self.device.Commit() }
    }
}

/// A child visual above the terminal swapchain in the same composition target.
pub struct CompositionOverlay {
    device: IDCompositionDevice,
    parent: IDCompositionVisual,
    visual: IDCompositionVisual,
}

impl CompositionOverlay {
    pub fn visual(&self) -> &IDCompositionVisual {
        &self.visual
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.device.Commit() }
    }
}

impl Drop for CompositionOverlay {
    fn drop(&mut self) {
        unsafe {
            let _ = self.parent.RemoveVisual(&self.visual);
        }
        let _ = self.commit();
    }
}

struct Resources {
    surface: wgpu::Surface<'static>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: PendingError,
}

impl Resources {
    fn new(composition: &Composition, width: u32, height: u32) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(descriptor);
        let surface = create_surface(&instance, composition)?;
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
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
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: 1,
            view_formats: vec![],
        };
        configure(&surface, &device, &config)?;
        composition.commit()?;
        Ok(Self {
            surface,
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

pub(crate) struct GpuSurface {
    // Drop the swapchain before its composition target and instance.
    surface: Option<wgpu::Surface<'static>>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub format: wgpu::TextureFormat,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: PendingError,
    suspended: bool,
    reconfigure: bool,
    composition: Composition,
}

impl GpuSurface {
    /// The host keeps `hwnd` alive on its owning thread until this object drops.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let composition = Composition::new(hwnd)?;
        let resources = Resources::new(&composition, width, height)?;
        Ok(Self {
            surface: Some(resources.surface),
            instance: resources.instance,
            adapter: resources.adapter,
            device: resources.device,
            queue: resources.queue,
            format: resources.config.format,
            config: resources.config,
            lost: resources.lost,
            fault: resources.fault,
            suspended: width == 0 || height == 0,
            reconfigure: false,
            composition,
        })
    }

    pub fn adapter_info(&self) -> Result<String> {
        let info = self.adapter.get_info();
        Ok(format!(
            "{}; PCI {:04x}:{:04x}; {:?} {:?}; DirectComposition premultiplied",
            info.name, info.vendor, info.device, info.backend, info.device_type
        ))
    }

    pub fn add_composition_overlay(&self) -> Result<CompositionOverlay> {
        let Composition { device, visual, .. } = &self.composition;
        let child = unsafe { device.CreateVisual()? };
        unsafe { visual.AddVisual(&child, true, None)? };
        Ok(CompositionOverlay {
            device: device.clone(),
            parent: visual.clone(),
            visual: child,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.suspended = width == 0 || height == 0;
        if self.suspended {
            return Ok(());
        }
        self.check_device()?;
        if self.config.width != width || self.config.height != height || self.reconfigure {
            self.config.width = width;
            self.config.height = height;
            self.configure()?;
        }
        Ok(())
    }

    /// Recreate GPU resources without creating a second target for the HWND.
    /// The caller rebuilds all grid pipelines and atlases after this returns.
    pub fn rebuild(&mut self) -> Result<()> {
        self.surface.take();
        let resources = Resources::new(&self.composition, self.config.width, self.config.height)?;
        self.surface = Some(resources.surface);
        self.instance = resources.instance;
        self.adapter = resources.adapter;
        self.device = resources.device;
        self.queue = resources.queue;
        self.format = resources.config.format;
        self.config = resources.config;
        self.lost = resources.lost;
        self.fault = resources.fault;
        self.reconfigure = false;
        Ok(())
    }

    /// Skip minimized/occluded windows; repair a stale swapchain once before retrying.
    pub fn acquire(&mut self) -> Result<Option<wgpu::SurfaceTexture>> {
        if self.suspended {
            return Ok(None);
        }
        self.check_device()?;
        if self.reconfigure {
            self.configure()?;
        }
        for attempt in 0..2 {
            let Some(surface) = self.surface.as_ref() else {
                return Err(device_lost());
            };
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame) => return Ok(Some(frame)),
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                    self.reconfigure = true;
                    return Ok(Some(frame));
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Outdated if attempt == 0 => self.configure()?,
                wgpu::CurrentSurfaceTexture::Lost if attempt == 0 => {
                    self.check_device()?;
                    self.surface.take();
                    self.surface = Some(create_surface(&self.instance, &self.composition)?);
                    self.configure()?;
                }
                wgpu::CurrentSurfaceTexture::Lost => return Err(device_lost()),
                wgpu::CurrentSurfaceTexture::Outdated => {
                    self.reconfigure = true;
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    return Err(failure("DX12 surface acquisition validation failed"));
                }
            }
        }
        Ok(None)
    }

    /// Call after submitting rendering commands for this frame to `queue`.
    pub fn present(&self, frame: wgpu::SurfaceTexture) -> Result<()> {
        self.check_device()?;
        self.queue.present(frame);
        self.composition.commit()?;
        self.check_device()
    }

    fn configure(&mut self) -> Result<()> {
        self.check_device()?;
        let surface = self.surface.as_ref().ok_or_else(device_lost)?;
        configure(surface, &self.device, &self.config)?;
        self.composition.commit()?;
        self.reconfigure = false;
        Ok(())
    }

    fn check_device(&self) -> Result<()> {
        if self.lost.load(Ordering::Acquire) {
            return Err(device_lost());
        }
        self.device
            .poll(wgpu::PollType::Poll)
            .map_err(|_| device_lost())?;
        if self.lost.load(Ordering::Acquire) {
            return Err(device_lost());
        }
        if let Some((code, message)) = self
            .fault
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            return Err(Error::new(code, message));
        }
        Ok(())
    }
}

fn create_surface(
    instance: &wgpu::Instance,
    composition: &Composition,
) -> Result<wgpu::Surface<'static>> {
    // wgpu retains its own COM reference. Our target and root visual outlive this surface.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(
            composition.visual.as_raw(),
        ))
    }
    .map_err(|error| failure(format!("DX12 composition surface: {error}")))
}

fn configure(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) -> Result<()> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    surface.configure(device, config);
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
    Ok(())
}

fn failure(message: impl Into<String>) -> Error {
    Error::new(E_FAIL, message.into())
}

fn device_lost() -> Error {
    Error::new(
        DXGI_ERROR_DEVICE_REMOVED,
        "wgpu DX12 device or surface lost",
    )
}
