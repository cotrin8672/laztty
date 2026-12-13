//! DX12 swapchain attached to the terminal's own premultiplied composition visual.

mod composition;
mod swapchain;

pub use composition::{CompositionOverlay, WebViewRoot};

use crate::composition_surface::CompositionSurfaces;
use composition::Composition;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use swapchain::{PendingError, Resources, Swapchain, device_lost, failure};
use windows::{
    Win32::Foundation::HWND,
    core::{Error, Result},
};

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

pub(crate) struct GpuSurface {
    // Drop swapchains before their composition target and instance.
    foreground: Swapchain,
    background: Option<Swapchain>,
    raster: Option<CompositionSurfaces>,
    raster_incomplete: bool,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    software: bool,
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
            software: resources.adapter.get_info().device_type == wgpu::DeviceType::Cpu,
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
        self.software = resources.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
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
        // On WARP a composition swapchain can expose partially rasterized
        // tiles during Present. Finish the submitted frame first. Hardware
        // queues and the transactional composition path stay asynchronous.
        let poll = if self.software && matches!(frame, RenderTarget::Swapchain(_)) {
            wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(5)),
            }
        } else {
            wgpu::PollType::Poll
        };
        self.poll_device(poll)?;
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
        self.poll_device(wgpu::PollType::Poll)
    }

    fn poll_device(&self, poll: wgpu::PollType) -> Result<()> {
        if self.lost.load(Ordering::Acquire) {
            return Err(device_lost());
        }
        self.device.poll(poll).map_err(|_| device_lost())?;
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
