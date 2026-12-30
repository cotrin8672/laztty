//! DX12 swapchain attached to the terminal's own premultiplied composition visual.

mod composition;
mod swapchain;

pub use composition::{CompositionOverlay, WebViewLayer};

use crate::composition_surface::CompositionSurfaces;
use composition::Composition;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use swapchain::{PendingError, Resources, Swapchain, device_lost, failure};
use windows::{
    Win32::Foundation::HWND,
    core::{Error, Result},
};

// SurfaceTexture is retained for one frame; boxing it would allocate per frame.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RenderTarget {
    Swapchain(rune_gpu::SurfaceTexture, Option<rune_gpu::Texture>),
    Composition(rune_gpu::Texture),
}

impl RenderTarget {
    pub(crate) fn texture(&self) -> &rune_gpu::Texture {
        match self {
            Self::Swapchain(frame, raster) => raster.as_ref().unwrap_or(&frame.texture),
            Self::Composition(texture) => texture,
        }
    }

    fn finish_pair(&self, background: Option<&Self>, encoder: &mut rune_gpu::CommandEncoder) {
        for target in background.into_iter().chain(std::iter::once(self)) {
            if let Self::Swapchain(frame, Some(raster)) = target {
                encoder.copy_texture_to_texture(
                    raster.as_image_copy(),
                    frame.texture.as_image_copy(),
                    raster.size(),
                );
            }
        }
    }
}

pub(crate) struct GpuSurface {
    // Drop swapchains before their composition target and instance.
    foreground: Option<Swapchain>,
    background: Option<Swapchain>,
    raster: Option<CompositionSurfaces>,
    raster_incomplete: bool,
    instance: Option<rune_gpu::Instance>,
    adapter: Option<rune_gpu::Adapter>,
    headless_adapter: Option<String>,
    software: bool,
    first_warp_frame: bool,
    pub(super) warp_pending: bool,
    pub device: rune_gpu::Device,
    pub queue: rune_gpu::Queue,
    pub format: rune_gpu::TextureFormat,
    config: rune_gpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: PendingError,
    suspended: bool,
    composition: Option<Composition>,
}

impl GpuSurface {
    /// The host keeps `hwnd` alive on its owning thread until this object drops.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        Self::with_adapter(hwnd, width, height, false)
    }

    fn with_adapter(
        hwnd: HWND,
        width: u32,
        height: u32,
        force_fallback_adapter: bool,
    ) -> Result<Self> {
        static REGISTER_WGSL: std::sync::Once = std::sync::Once::new();
        REGISTER_WGSL.call_once(rune::gpu::register_wgsl_compiler);
        let composition = Composition::new(hwnd)?;
        let resources = Resources::new(&composition, width, height, force_fallback_adapter)?;
        Ok(Self {
            foreground: Some(resources.foreground),
            background: None,
            raster: None,
            raster_incomplete: false,
            instance: Some(resources.instance),
            first_warp_frame: true,
            warp_pending: false,
            software: resources.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu,
            adapter: Some(resources.adapter),
            headless_adapter: None,
            device: resources.device,
            queue: resources.queue,
            format: resources.config.format,
            config: resources.config,
            lost: resources.lost,
            fault: resources.fault,
            suspended: width == 0 || height == 0,
            composition: Some(composition),
        })
    }

    pub(crate) fn headless_warp(width: u32, height: u32) -> Result<Self> {
        static REGISTER_WGSL: std::sync::Once = std::sync::Once::new();
        REGISTER_WGSL.call_once(rune::gpu::register_wgsl_compiler);
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::DX12;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = crate::ready(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            power_preference: rune_gpu::PowerPreference::LowPower,
            force_fallback_adapter: true,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|error| failure(format!("DX12 WARP adapter: {error}")))?;
        let info = adapter.get_info();
        let format = rune_gpu::TextureFormat::Bgra8Unorm;
        let (device, queue) = crate::ready(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("laztty offscreen DX12"),
            required_limits: rune_gpu::Limits {
                max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                ..Default::default()
            },
            memory_hints: rune_gpu::MemoryHints::Performance,
            ..Default::default()
        }))
        .map_err(|error| failure(format!("DX12 WARP device: {error}")))?;
        let adapter = format!("{}; WARP {:?}", info.name, info.backend);
        Ok(Self::headless(
            device, queue, format, width, height, adapter,
        ))
    }

    fn headless(
        device: rune_gpu::Device,
        queue: rune_gpu::Queue,
        format: rune_gpu::TextureFormat,
        width: u32,
        height: u32,
        adapter: String,
    ) -> Self {
        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| on_lost.store(true, Ordering::Release));
        let config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            format,
            color_space: rune_gpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
            present_mode: rune_gpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: 1,
            view_formats: vec![],
        };
        Self {
            foreground: None,
            background: None,
            raster: None,
            raster_incomplete: false,
            instance: None,
            adapter: None,
            headless_adapter: Some(adapter),
            software: true,
            first_warp_frame: false,
            warp_pending: false,
            device,
            queue,
            format,
            config,
            lost,
            fault: Arc::new(std::sync::Mutex::new(None)),
            suspended: width == 0 || height == 0,
            composition: None,
        }
    }

    pub fn adapter_info(&self) -> Result<String> {
        if let Some(adapter) = &self.adapter {
            let info = adapter.get_info();
            return Ok(format!(
                "{}; PCI {:04x}:{:04x}; {:?} {:?}; DirectComposition premultiplied",
                info.name, info.vendor, info.device, info.backend, info.device_type
            ));
        }
        Ok(self
            .headless_adapter
            .clone()
            .unwrap_or_else(|| "headless DX12".into()))
    }

    pub fn add_composition_overlay(&self) -> Result<CompositionOverlay> {
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| failure("headless surface has no composition"))?;
        composition.drawing(&self.device)?;
        composition.add_overlay(WebViewLayer::Overlay)
    }

    pub fn add_terminal_webview(&mut self) -> Result<CompositionOverlay> {
        self.check_device()?;
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| failure("headless surface has no composition"))?;
        if self.background.is_none() {
            let instance = self
                .instance
                .as_ref()
                .ok_or_else(|| failure("headless surface has no instance"))?;
            self.background = Some(Swapchain::new(instance, &composition.root)?);
        }
        composition.drawing(&self.device)?;
        composition.add_overlay(WebViewLayer::Inline)
    }

    pub fn commit_composition(&self) -> Result<()> {
        let Some(composition) = &self.composition else {
            return Ok(());
        };
        if !self.raster_incomplete {
            composition.commit()?;
        }
        Ok(())
    }

    pub fn composition_pending(&self) -> bool {
        self.composition
            .as_ref()
            .is_some_and(|composition| composition.dirty.get())
    }

    // Leave faults for the normal frame path, which owns device recovery.
    pub(super) fn can_commit_overlay(&self) -> bool {
        !self.raster_incomplete
            && !self.lost.load(Ordering::Acquire)
            && self.fault.lock().is_ok_and(|fault| fault.is_none())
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
            let Some(foreground) = &mut self.foreground else {
                return Ok(());
            };
            if self.warp_pending {
                // Surface::configure waits for an idle device. Apply only the
                // latest size on the first acquisition after the queue drains.
                foreground.reconfigure = true;
                return Ok(());
            }
            let composition = self
                .composition
                .as_ref()
                .ok_or_else(|| failure("headless surface has no composition"))?;
            if composition.transactional.get() {
                return Ok(());
            }
            let result = foreground.configure(&self.device, &self.config, composition);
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
        let Some(foreground) = &mut self.foreground else {
            return Err(failure("headless surface cannot rebuild swapchains"));
        };
        foreground.surface.take();
        if let Some(background) = &mut self.background {
            background.surface.take();
        }
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| failure("headless surface has no composition"))?;
        let resources = Resources::new(composition, self.config.width, self.config.height, false)?;
        composition.rebuild_drawing(&resources.device)?;
        if self.background.is_some() {
            self.background = Some(Swapchain::new(&resources.instance, &composition.root)?);
        }
        self.foreground = Some(resources.foreground);
        self.instance = Some(resources.instance);
        self.software = resources.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu;
        self.first_warp_frame = true;
        self.warp_pending = false;
        self.adapter = Some(resources.adapter);
        self.headless_adapter = None;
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
        // Never queue more work or repeat a blocking wait while WARP is behind.
        if self.warp_pending {
            if !self.poll_device(Some(Duration::ZERO))? {
                return Ok(None);
            }
            self.warp_pending = false;
        } else {
            self.check_device()?;
        }
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| failure("headless surface cannot acquire"))?;
        if composition.transactional.get() {
            let layered = self.background.is_some();
            if self
                .raster
                .as_ref()
                .is_none_or(|raster| !raster.matches(&self.config, layered))
            {
                let created = CompositionSurfaces::new(
                    &self.device,
                    composition.drawing(&self.device)?,
                    &self.config,
                    layered,
                );
                match created {
                    Ok(raster) => self.raster = Some(raster),
                    Err(error) => {
                        self.check_device()?;
                        return Err(error);
                    }
                }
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
        let foreground = self
            .foreground
            .as_mut()
            .ok_or_else(|| failure("headless surface has no foreground"))?;
        let instance = self
            .instance
            .as_ref()
            .ok_or_else(|| failure("headless surface has no instance"))?;
        let output = foreground.acquire(instance, &self.device, &self.config, composition);
        if output.is_err() {
            self.check_device()?;
        }
        output
    }

    pub fn acquire_background(&mut self) -> Result<Option<RenderTarget>> {
        if let Some(raster) = &self.raster {
            return Ok(raster.background().map(RenderTarget::Composition));
        }
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| failure("headless surface has no composition"))?;
        let instance = self
            .instance
            .as_ref()
            .ok_or_else(|| failure("headless surface has no instance"))?;
        let background = self.background.as_mut().ok_or_else(device_lost)?;
        let output = background.acquire(instance, &self.device, &self.config, composition);
        if output.is_err() {
            self.check_device()?;
        }
        output
    }

    fn submit_frame(
        &mut self,
        frame: &RenderTarget,
        background: Option<&RenderTarget>,
        mut encoder: rune_gpu::CommandEncoder,
    ) {
        frame.finish_pair(background, &mut encoder);
        #[cfg(test)]
        record_present_order("submit");
        self.queue.submit([encoder.finish()]);
    }

    /// Keep WARP clears and tile draws off the composition buffers. Copy only
    /// the completed raster and include the copy in the same bounded wait.
    pub fn present(
        &mut self,
        frame: RenderTarget,
        background: Option<RenderTarget>,
        mut encoder: rune_gpu::CommandEncoder,
    ) -> Result<bool> {
        let composition_frame = matches!(frame, RenderTarget::Composition(_));
        if let Some(raster) = &self.raster
            && composition_frame
        {
            raster.transition_for_d3d11(&mut encoder, background.is_some());
            raster.wait_before_d3d12(&self.queue)?;
        }
        self.submit_frame(&frame, background.as_ref(), encoder);
        let wait = (self.software && matches!(frame, RenderTarget::Swapchain(..))).then(|| {
            // A cold WARP submission can take seconds. Let the HWND process input
            // while it warms up; the next draw uses the latest size and scene.
            if std::mem::take(&mut self.first_warp_frame) {
                Duration::ZERO
            } else {
                Duration::from_secs(5)
            }
        });
        if !self.poll_device(wait)? {
            // Drop both unpresented textures. The host will poll on a timer.
            self.warp_pending = true;
            return Ok(false);
        }
        let paint_background = background.is_some();
        match (frame, background) {
            (RenderTarget::Composition(_), None | Some(RenderTarget::Composition(_))) => {
                self.raster_incomplete = true;
                let composition = self
                    .composition
                    .as_ref()
                    .ok_or_else(|| failure("headless surface has no composition"))?;
                let raster = self.raster.as_mut().ok_or_else(device_lost)?;
                let ready_value = raster.signal_after_d3d12(&self.queue)?;
                raster.stage(
                    &composition.foreground,
                    &composition.root,
                    paint_background,
                    ready_value,
                )?;
                self.check_device()?;
                self.raster_incomplete = false;
                composition.dirty.set(true);
            }
            (
                RenderTarget::Swapchain(frame, _),
                background @ (None | Some(RenderTarget::Swapchain(..))),
            ) => {
                if let Some(RenderTarget::Swapchain(background, _)) = background {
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
        if let Some(foreground) = &mut self.foreground {
            foreground.needs_paint = false;
        }
        Ok(true)
    }

    pub(super) fn check_device(&self) -> Result<()> {
        self.poll_device(None).map(drop)
    }

    fn poll_device(&self, wait: Option<Duration>) -> Result<bool> {
        if self.lost.load(Ordering::Acquire) {
            return Err(device_lost());
        }
        let completed = match wait {
            Some(timeout) => warp_completed(&self.device, timeout)?,
            None => poll_nonblocking(&self.device)?,
        };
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
        Ok(completed)
    }
}

fn poll_nonblocking(device: &rune_gpu::Device) -> Result<bool> {
    use rune_gpu::health::{self, PollFailed};
    match health::poll(device, rune_gpu::PollType::Poll) {
        Ok(_) => Ok(true),
        Err(PollFailed::Lost) => Err(device_lost()),
        Err(PollFailed::Wait(error)) => Err(failure(format!("rune-gpu DX12 poll: {error}"))),
    }
}

fn warp_completed(device: &rune_gpu::Device, timeout: Duration) -> Result<bool> {
    use rune_gpu::health::{self, PollFailed};
    // Rune also checks for DX12 removal, which can stall a fence before
    // Rune delivers the device-lost callback.
    let poll = rune_gpu::PollType::Wait {
        submission_index: None,
        timeout: Some(timeout),
    };
    match health::poll(device, poll) {
        Ok(_) => Ok(true),
        Err(PollFailed::Wait(rune_gpu::PollError::Timeout)) => Ok(false),
        Err(PollFailed::Lost) => Err(device_lost()),
        Err(PollFailed::Wait(error)) => Err(failure(format!("rune-gpu DX12 poll: {error}"))),
    }
}

#[cfg(test)]
thread_local! {
    static TEST_PRESENT_ORDER: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn record_present_order(event: &'static str) {
    TEST_PRESENT_ORDER.with(|order| order.borrow_mut().push(event));
}

#[cfg(test)]
fn clear_present_order() {
    TEST_PRESENT_ORDER.with(|order| order.borrow_mut().clear());
}

#[cfg(test)]
fn present_order() -> Vec<&'static str> {
    TEST_PRESENT_ORDER.with(|order| order.borrow().clone())
}

#[test]
fn warp_copies_the_complete_foreground_and_background_to_distinct_swapchains() -> Result<()> {
    use crate::test_support::{HiddenWindow, read_surface_texture};

    fn destination(target: &RenderTarget) -> &rune_gpu::Texture {
        let RenderTarget::Swapchain(frame, _) = target else {
            panic!("expected a DXGI swapchain");
        };
        &frame.texture
    }

    let window = HiddenWindow::new(windows::core::w!("WARP raster copy"))?;
    let mut surface = GpuSurface::with_adapter(window.0, 79, 53, true)?;
    assert!(surface.software);
    // Request readback only here. Keep both buffers acquired until the copies
    // have been checked, since DXGI owns their contents again after Present.
    surface.config.usage |= rune_gpu::TextureUsages::COPY_SRC;
    surface.foreground.as_mut().unwrap().reconfigure = true;
    surface.background = Some(Swapchain::new(
        surface.instance.as_ref().unwrap(),
        &surface.composition.as_ref().unwrap().root,
    )?);
    let foreground = surface.acquire()?.expect("foreground");
    let background = surface.acquire_background()?.expect("background");
    let mut encoder = surface.device.create_command_encoder(&Default::default());
    for (target, color) in [
        (&foreground, rune_gpu::Color::RED),
        (&background, rune_gpu::Color::GREEN),
    ] {
        // Erase the destination last so direct rendering and omitted copies
        // both leave black pixels, independent of the initial buffer contents.
        for (texture, clear) in [
            (target.texture(), color),
            (destination(target), rune_gpu::Color::BLACK),
        ] {
            let view = texture.create_view(&Default::default());
            let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(clear),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
    }
    foreground.finish_pair(Some(&background), &mut encoder);
    surface.queue.submit([encoder.finish()]);
    for (name, target, bgra) in [
        ("foreground", &foreground, [0, 0, 255, 255]),
        ("background", &background, [0, 255, 0, 255]),
    ] {
        let pixels = read_surface_texture(&surface, destination(target))?;
        assert_eq!(pixels.len(), 79 * 53);
        for (index, pixel) in pixels.iter().enumerate() {
            assert_eq!(*pixel, bgra, "{name} pixel {index}");
        }
    }
    surface.check_device()
}

#[test]
fn warp_timeout_defers_present_and_resize_until_the_same_queue_recovers() -> Result<()> {
    use rune_gpu::win_com::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};

    let window = crate::test_support::HiddenWindow::new(windows::core::w!("Deferred WARP resize"))?;
    let mut surface = GpuSurface::with_adapter(window.0, 160, 160, true)?;
    assert!(surface.software);
    let frame = surface.acquire()?.expect("initial swapchain texture");
    // SAFETY: Both the fence and queue belong to this live DX12 test device.
    let fence = unsafe {
        let fence: ID3D12Fence = surface
            .device
            .raw_d3d12_device()
            .CreateFence(0, D3D12_FENCE_FLAG_NONE)
            .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        surface
            .queue
            .wait_d3d12_fence(&fence, 1)
            .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        fence
    };
    // Release on panic or a blocking configure regression as well as on success.
    let (release, gate) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = gate.recv_timeout(Duration::from_secs(20));
        // SAFETY: The worker owns the fence and is its only signaler.
        unsafe { fence.Signal(1) }.expect("release the WARP queue");
        result
    });
    assert!(
        frame
            .texture()
            .usage()
            .contains(rune_gpu::TextureUsages::COPY_SRC)
    );
    let encoder = surface.device.create_command_encoder(&Default::default());
    let start = std::time::Instant::now();
    assert!(!surface.present(frame, None, encoder)?);
    assert!(surface.warp_pending && surface.foreground.as_ref().unwrap().needs_paint);
    surface.resize(120, 100)?;
    surface.resize(140, 110)?;
    assert!(surface.foreground.as_ref().unwrap().reconfigure);
    for _ in 0..3 {
        assert!(surface.acquire()?.is_none());
    }

    assert!(
        start.elapsed() < Duration::from_secs(3),
        "cold present, resize and polling must not block on the WARP fence"
    );
    release.send(()).unwrap();
    worker.join().unwrap().expect("unexpected blocking wait");
    assert!(warp_completed(&surface.device, Duration::from_secs(5))?);
    let frame = surface.acquire()?.expect("resized swapchain texture");
    assert!(!surface.warp_pending && !surface.foreground.as_ref().unwrap().reconfigure);
    assert_eq!(
        (frame.texture().width(), frame.texture().height()),
        (140, 110)
    );
    let encoder = surface.device.create_command_encoder(&Default::default());
    assert!(surface.present(frame, None, encoder)?);
    assert!(!surface.foreground.as_ref().unwrap().needs_paint);
    Ok(())
}

/// Exercises shared D3D12/D3D11 staging across same-size frame reuse and resize.
/// The second frame is submitted before waiting on the first frame's release fence,
/// and pixel checks use the D3D11 view of both shared textures. DirectComposition
/// atlas placement itself is exercised by the desktop E2E checks.
#[test]
fn composition_shared_textures_stage_across_two_frames_and_resize() -> Result<()> {
    use crate::test_support::HiddenWindow;

    fn clear(
        encoder: &mut rune_gpu::CommandEncoder,
        texture: &rune_gpu::Texture,
        color: rune_gpu::Color,
    ) {
        let view = texture.create_view(&Default::default());
        let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(color),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }

    let window = HiddenWindow::with_size(windows::core::w!("Composition shared staging"), 79, 53)?;
    let mut surface = GpuSurface::with_adapter(window.0, 79, 53, true)?;
    let mut overlay = surface.add_terminal_webview()?;
    assert!(!overlay.needs_bgra_upload());
    assert!(surface.composition.as_ref().unwrap().transactional.get());
    for (width, height, frames) in [
        (
            79,
            53,
            [
                (rune_gpu::Color::RED, rune_gpu::Color::BLUE),
                (rune_gpu::Color::GREEN, rune_gpu::Color::RED),
            ],
        ),
        (
            93,
            61,
            [
                (rune_gpu::Color::BLUE, rune_gpu::Color::GREEN),
                (rune_gpu::Color::RED, rune_gpu::Color::BLUE),
            ],
        ),
    ] {
        surface.resize(width, height)?;
        for (index, (foreground_color, background_color)) in frames.into_iter().enumerate() {
            // Reuse the same overlay across both same-size paints and the resize.
            // An invalid upload must leave the pending composition unchanged.
            let dirty = surface.composition_pending();
            assert!(overlay.set_bgra(width, height, &[]).is_err());
            assert_eq!(surface.composition_pending(), dirty);
            let pixels = [0, 32, 64, 128].repeat((width * height) as usize);
            overlay.set_bgra(width, height, &pixels)?;
            assert!(surface.composition_pending());
            let frame = surface.acquire()?.expect("composition foreground");
            let backdrop = surface
                .acquire_background()?
                .expect("composition background");
            let RenderTarget::Composition(texture) = &frame else {
                panic!("expected a DirectComposition foreground surface");
            };
            let RenderTarget::Composition(backdrop_texture) = &backdrop else {
                panic!("expected a DirectComposition background surface");
            };
            assert_eq!((texture.width(), texture.height()), (width, height));
            assert_eq!(
                (backdrop_texture.width(), backdrop_texture.height()),
                (width, height)
            );
            let foreground = texture.clone();
            let background = backdrop_texture.clone();
            let mut encoder = surface.device.create_command_encoder(&Default::default());
            clear(&mut encoder, &foreground, foreground_color);
            clear(&mut encoder, &background, background_color);
            assert!(surface.present(frame, Some(backdrop), encoder)?);
            if index == 1 {
                let raster = surface.raster.as_ref().expect("composition surfaces");
                raster.wait_released()?;
                surface.commit_composition()?;
                let (fg_bgra, bg_bgra) = match (width, height) {
                    (79, 53) => ([0, 255, 0, 255], [0, 0, 255, 255]),
                    _ => ([0, 0, 255, 255], [255, 0, 0, 255]),
                };
                let fg_pixels = raster.read_shared_pixels(false)?;
                let bg_pixels = raster.read_shared_pixels(true)?;
                assert_eq!(fg_pixels[0], fg_bgra);
                assert_eq!(bg_pixels[0], bg_bgra);
                assert!(fg_pixels.iter().all(|&pixel| pixel == fg_bgra));
                assert!(bg_pixels.iter().all(|&pixel| pixel == bg_bgra));
            }
        }
    }
    // A static page gets no paint callback after a renderer rebuild.
    assert!(!overlay.needs_bgra_upload());
    surface.rebuild()?;
    assert!(overlay.needs_bgra_upload());
    assert!(overlay.set_bgra(93, 61, &[]).is_err());
    assert!(overlay.needs_bgra_upload());
    overlay.set_bgra(93, 61, &[0, 32, 64, 128].repeat(93 * 61))?;
    assert!(!overlay.needs_bgra_upload());
    surface.commit_composition()?;
    Ok(())
}

#[test]
fn composition_present_waits_for_release_before_signaling_ready() -> Result<()> {
    use crate::test_support::HiddenWindow;
    use rune_gpu::win_com::ID3D12Fence;

    struct ReleaseOnDrop(ID3D12Fence, u64);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            // SAFETY: CPU-signaling the live shared fence releases any queued wait.
            let _ = unsafe { self.0.Signal(self.1) };
        }
    }

    fn completed(fence: &ID3D12Fence) -> u64 {
        // SAFETY: plain status query on a live D3D12 fence.
        unsafe { fence.GetCompletedValue() }
    }

    let window = HiddenWindow::with_size(windows::core::w!("Composition release gate"), 79, 53)?;
    let mut surface = GpuSurface::with_adapter(window.0, 79, 53, true)?;
    let _overlay = surface.add_terminal_webview()?;
    let frame = surface.acquire()?.expect("composition foreground");
    let backdrop = surface
        .acquire_background()?
        .expect("composition background");
    let (release_fence, ready_fence) = {
        let raster = surface.raster.as_mut().expect("composition surfaces");
        (raster.test_release_fence(), raster.test_ready_fence())
    };
    let _guard = ReleaseOnDrop(release_fence.clone(), 2);
    // Frame 1 completes normally and advances both fences to value 1.
    let encoder = surface.device.create_command_encoder(&Default::default());
    assert!(surface.present(frame, Some(backdrop), encoder)?);
    surface
        .raster
        .as_ref()
        .expect("composition surfaces")
        .wait_released()?;
    assert_eq!(completed(&ready_fence), 1);

    // Frame 2 waits for release value 2. Signal it from another thread after a
    // delay so removing the wait (or signaling ready before waiting) makes
    // present return immediately and fail the elapsed-time check.
    let frame = surface.acquire()?.expect("composition foreground");
    let backdrop = surface
        .acquire_background()?
        .expect("composition background");
    surface
        .raster
        .as_mut()
        .expect("composition surfaces")
        .set_test_release_value(2);
    let signal_fence = release_fence.clone();
    let (start_signal, signal_rx) = std::sync::mpsc::channel::<()>();
    let signaller = std::thread::spawn(move || {
        signal_rx.recv().expect("test signals start");
        std::thread::sleep(Duration::from_millis(250));
        // SAFETY: the shared fence is live until the test joins this thread.
        let result = unsafe { signal_fence.Signal(2) };
        result.map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
    });
    clear_present_order();
    let encoder = surface.device.create_command_encoder(&Default::default());
    assert!(surface.present(frame, Some(backdrop), encoder)?);
    assert_eq!(
        present_order(),
        ["wait", "submit", "ready"],
        "the release wait must precede the queue submission"
    );
    assert_eq!(
        completed(&ready_fence),
        1,
        "present advanced ready before the release fence"
    );
    let started = std::time::Instant::now();
    start_signal.send(()).expect("start signaller");
    surface
        .raster
        .as_ref()
        .expect("composition surfaces")
        .wait_released()?;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200),
        "presentation completed before the release fence was signaled: {elapsed:?}"
    );
    assert!(completed(&ready_fence) >= 2);
    assert!(completed(&release_fence) >= 3);
    signaller.join().expect("signaler thread")?;
    Ok(())
}
