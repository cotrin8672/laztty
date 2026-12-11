//! DX12 swapchain attached to the terminal's own premultiplied composition visual.

use crate::composition_surface::CompositionSurfaces;

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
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
    root: IDCompositionVisual,
    inline: IDCompositionVisual,
    foreground: IDCompositionVisual,
    overlay: IDCompositionVisual,
    dirty: Rc<Cell<bool>>,
    transactional: Cell<bool>,
}

impl Composition {
    fn new(hwnd: HWND) -> Result<Self> {
        // SAFETY: `hwnd` is a valid live window handle and all DirectComposition visuals belong to `device`.
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root = device.CreateVisual()?;
            let inline = device.CreateVisual()?;
            let foreground = device.CreateVisual()?;
            let overlay = device.CreateVisual()?;
            // Root content is always below its children. Put socket WebViews
            // below the terminal foreground and legacy overlays above it.
            root.AddVisual(&inline, true, None)?;
            root.AddVisual(&foreground, true, &inline)?;
            root.AddVisual(&overlay, true, &foreground)?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
                inline,
                foreground,
                overlay,
                dirty: Rc::new(Cell::new(true)),
                transactional: Cell::new(false),
            })
        }
    }

    fn commit(&self) -> Result<()> {
        if self.dirty.get() {
            // SAFETY: `self.device` is a live `IDCompositionDevice`.
            unsafe { self.device.Commit()? };
            self.dirty.set(false);
        }
        Ok(())
    }

    fn add_overlay(&self, parent: &IDCompositionVisual) -> Result<CompositionOverlay> {
        // SAFETY: `self.device` is a live `IDCompositionDevice`.
        let visual = unsafe { self.device.CreateVisual()? };
        // SAFETY: `parent` and `visual` belong to `self.device`.
        unsafe { parent.AddVisual(&visual, true, None)? };
        self.dirty.set(true);
        self.transactional.set(true);
        Ok(CompositionOverlay {
            parent: parent.clone(),
            visual,
            dirty: Rc::clone(&self.dirty),
        })
    }
}

/// A child visual in one of the WebView layers in the window's composition tree.
pub struct CompositionOverlay {
    parent: IDCompositionVisual,
    visual: IDCompositionVisual,
    dirty: Rc<Cell<bool>>,
}

impl CompositionOverlay {
    pub fn visual(&self) -> &IDCompositionVisual {
        &self.visual
    }

    pub fn place_above(&self, sibling: &Self) -> Result<()> {
        if self.parent == sibling.parent {
            self.mark_changed();
            // SAFETY: `self.visual` and `sibling.visual` are live children of `self.parent`.
            unsafe {
                self.parent.RemoveVisual(&self.visual)?;
                self.parent.AddVisual(&self.visual, true, &sibling.visual)?;
            }
        }
        Ok(())
    }

    /// Record property updates made through `visual()` in the window's next commit.
    pub fn mark_changed(&self) {
        self.dirty.set(true);
    }
}

impl Drop for CompositionOverlay {
    fn drop(&mut self) {
        self.mark_changed();
        // SAFETY: `self.parent` and `self.visual` are live COM objects; removing once on drop is valid.
        unsafe {
            let _ = self.parent.RemoveVisual(&self.visual);
        }
    }
}

struct Swapchain {
    surface: Option<wgpu::Surface<'static>>,
    visual: IDCompositionVisual,
    reconfigure: bool,
    needs_paint: bool,
}

impl Swapchain {
    fn new(instance: &wgpu::Instance, visual: &IDCompositionVisual) -> Result<Self> {
        Ok(Self {
            surface: Some(create_surface(instance, visual)?),
            visual: visual.clone(),
            reconfigure: true,
            needs_paint: true,
        })
    }

    fn configure(
        &mut self,
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<()> {
        // wgpu-hal sets the visual's content while configuring a DXGI swapchain.
        self.reconfigure = true;
        composition.dirty.set(true);
        let surface = self.surface.as_ref().ok_or_else(device_lost)?;
        configure(surface, device, config)?;
        self.reconfigure = false;
        self.needs_paint = true;
        Ok(())
    }

    fn acquire(
        &mut self,
        instance: &wgpu::Instance,
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        composition: &Composition,
    ) -> Result<Option<wgpu::SurfaceTexture>> {
        if self.reconfigure {
            self.configure(device, config, composition)?;
        }
        for attempt in 0..2 {
            let surface = self.surface.as_ref().ok_or_else(device_lost)?;
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame) => return Ok(Some(frame)),
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                    self.reconfigure = true;
                    return Ok(Some(frame));
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Outdated if attempt == 0 => {
                    self.configure(device, config, composition)?;
                }
                wgpu::CurrentSurfaceTexture::Lost if attempt == 0 => {
                    self.surface.take();
                    self.surface = Some(create_surface(instance, &self.visual)?);
                    self.configure(device, config, composition)?;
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
}

struct Resources {
    foreground: Swapchain,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: PendingError,
}

pub(crate) enum RenderTarget {
    Swapchain(wgpu::SurfaceTexture),
    Composition(wgpu::Texture),
}

impl RenderTarget {
    pub(crate) fn texture(&self) -> &wgpu::Texture {
        match self {
            Self::Swapchain(frame) => &frame.texture,
            Self::Composition(texture) => texture,
        }
    }
}

impl Resources {
    fn new(composition: &Composition, width: u32, height: u32) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(descriptor);
        let mut foreground = Swapchain::new(&instance, &composition.foreground)?;
        let surface = foreground.surface.as_ref().expect("new foreground surface");
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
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

pub(crate) struct GpuSurface {
    // Drop swapchains before their composition target and instance.
    foreground: Swapchain,
    background: Option<Swapchain>,
    raster: Option<CompositionSurfaces>,
    raster_incomplete: bool,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub format: wgpu::TextureFormat,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: PendingError,
    suspended: bool,
    composition: Composition,
}

impl GpuSurface {
    /// The host keeps `hwnd` alive on its owning thread until this object drops.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let composition = Composition::new(hwnd)?;
        let resources = Resources::new(&composition, width, height)?;
        Ok(Self {
            foreground: resources.foreground,
            background: None,
            raster: None,
            raster_incomplete: false,
            instance: resources.instance,
            adapter: resources.adapter,
            device: resources.device,
            queue: resources.queue,
            format: resources.config.format,
            config: resources.config,
            lost: resources.lost,
            fault: resources.fault,
            suspended: width == 0 || height == 0,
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
        self.composition.add_overlay(&self.composition.overlay)
    }

    pub fn add_terminal_webview(&mut self) -> Result<CompositionOverlay> {
        if self.background.is_none() {
            self.check_device()?;
            self.background = Some(Swapchain::new(&self.instance, &self.composition.root)?);
        }
        self.composition.add_overlay(&self.composition.inline)
    }

    pub fn commit_composition(&self) -> Result<()> {
        if !self.raster_incomplete {
            self.composition.commit()?;
        }
        Ok(())
    }

    pub fn composition_pending(&self) -> bool {
        self.composition.dirty.get()
    }

    pub fn has_background(&self) -> bool {
        self.background.is_some()
    }

    pub fn background_needs_paint(&self) -> bool {
        self.background
            .as_ref()
            .is_some_and(|background| background.needs_paint || background.reconfigure)
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.suspended = width == 0 || height == 0;
        if self.suspended {
            return Ok(());
        }
        self.check_device()?;
        if self.config.width != width || self.config.height != height {
            self.config.width = width;
            self.config.height = height;
            if let Some(background) = &mut self.background {
                background.reconfigure = true;
            }
            if self.composition.transactional.get() {
                return Ok(());
            }
            let result = self
                .foreground
                .configure(&self.device, &self.config, &self.composition);
            if result.is_err() {
                self.check_device()?;
            }
            result?;
        }
        Ok(())
    }

    /// Recreate GPU resources without creating a second target for the HWND.
    /// The caller rebuilds all grid pipelines and atlases after this returns.
    pub fn rebuild(&mut self) -> Result<()> {
        self.raster.take();
        self.foreground.surface.take();
        if let Some(background) = &mut self.background {
            background.surface.take();
        }
        let resources = Resources::new(&self.composition, self.config.width, self.config.height)?;
        if self.background.is_some() {
            self.background = Some(Swapchain::new(&resources.instance, &self.composition.root)?);
        }
        self.foreground = resources.foreground;
        self.instance = resources.instance;
        self.adapter = resources.adapter;
        self.device = resources.device;
        self.queue = resources.queue;
        self.format = resources.config.format;
        self.config = resources.config;
        self.lost = resources.lost;
        self.fault = resources.fault;
        Ok(())
    }

    /// Skip minimized/occluded windows; repair a stale swapchain once before retrying.
    pub fn acquire(&mut self) -> Result<Option<RenderTarget>> {
        if self.suspended {
            return Ok(None);
        }
        self.check_device()?;
        if self.composition.transactional.get() {
            let layered = self.background.is_some();
            if self
                .raster
                .as_ref()
                .is_none_or(|raster| !raster.matches(&self.config, layered))
            {
                self.raster = Some(CompositionSurfaces::new(
                    &self.device,
                    &self.queue,
                    &self.composition.device,
                    &self.config,
                    layered,
                )?);
                if let Some(background) = &mut self.background {
                    background.needs_paint = true;
                }
            }
            let raster = self
                .raster
                .as_ref()
                .expect("initialized composition surfaces");
            return Ok(Some(RenderTarget::Composition(raster.foreground())));
        }
        let output = self.foreground.acquire(
            &self.instance,
            &self.device,
            &self.config,
            &self.composition,
        );
        if output.is_err() {
            self.check_device()?;
        }
        Ok(output?.map(RenderTarget::Swapchain))
    }

    pub fn acquire_background(&mut self) -> Result<Option<RenderTarget>> {
        if let Some(raster) = &self.raster {
            return Ok(raster.background().map(RenderTarget::Composition));
        }
        let background = self.background.as_mut().ok_or_else(device_lost)?;
        let output = background.acquire(
            &self.instance,
            &self.device,
            &self.config,
            &self.composition,
        );
        if output.is_err() {
            self.check_device()?;
        }
        Ok(output?.map(RenderTarget::Swapchain))
    }

    /// Call after submitting rendering commands for this frame to `queue`.
    pub fn present(&mut self, frame: RenderTarget, background: Option<RenderTarget>) -> Result<()> {
        self.check_device()?;
        let paint_background = background.is_some();
        match (frame, background) {
            (RenderTarget::Composition(_), None | Some(RenderTarget::Composition(_))) => {
                self.raster_incomplete = true;
                let raster = self.raster.as_mut().ok_or_else(device_lost)?;
                raster.stage(
                    &self.composition.foreground,
                    &self.composition.root,
                    paint_background,
                )?;
                self.check_device()?;
                self.raster_incomplete = false;
                self.composition.dirty.set(true);
            }
            (
                RenderTarget::Swapchain(frame),
                background @ (None | Some(RenderTarget::Swapchain(_))),
            ) => {
                if let Some(RenderTarget::Swapchain(background)) = background {
                    self.queue.present(background);
                }
                self.queue.present(frame);
                self.check_device()?;
            }
            _ => return Err(failure("mixed DXGI and DirectComposition render targets")),
        }
        if paint_background && let Some(chain) = &mut self.background {
            chain.needs_paint = false;
            chain.reconfigure = false;
        }
        self.foreground.needs_paint = false;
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
