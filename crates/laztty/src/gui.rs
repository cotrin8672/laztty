use crate::{
    keyboard::LeaderImeGate,
    options::{Background, Options},
};
use anyhow::{Context, Result, ensure};
use laztty_render::Renderer;
use std::{marker::PhantomData, rc::Rc, time::Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Dwm::{
        DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute,
    },
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{DispatchMessageW, MSG},
};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::{StartCause, WindowEvent as WinitEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    platform::windows::{EventLoopBuilderExtWindows, IconExtWindows, WindowAttributesExtWindows},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Icon, Theme, Window, WindowId},
};

const APP_ICON_RESOURCE: u16 = 1;

#[derive(Clone, Copy)]
pub(crate) enum Wake {
    Output,
    Script,
    ConfigChanged,
    WebView,
    Exit,
    PointerCancelled,
    PointerCancelCheck,
    KittyDnd,
}

/// Windows may deliver another event synchronously inside a clipboard, IME
/// or sizing call. Queue owned scalar events while the host is borrowed.
pub(crate) enum WindowEvent {
    FlushKeyboard,
    CheckDeadlines,
    TaskbarButtonCreated,
    Message(u32, WPARAM, LPARAM),
    /// Pointer over the non-client area, in client coordinates.
    NonClientMove(POINT),
    /// A native button event has its own client coordinates, even after CursorLeft.
    MouseButtonAt(winit::event::ElementState, winit::event::MouseButton, POINT),
    NonClientLeave,
    /// A click released on the Maximize button reported as `HTMAXBUTTON`.
    MaximizeButton,
    Winit(WinitEvent),
    Wake(Wake),
}

pub(crate) trait EventDispatcher {
    fn dispatch(&self, event: WindowEvent) -> Result<(bool, Option<Instant>)>;
}

pub(crate) fn run_event_loop<D, F>(create: F) -> Result<()>
where
    D: EventDispatcher,
    F: FnOnce(&ActiveEventLoop, EventLoopProxy<Wake>, Rc<LeaderImeGate>) -> Result<Rc<D>>,
{
    let ime_gate = Rc::new(LeaderImeGate::default());
    let hook_gate = Rc::clone(&ime_gate);
    let event_loop = EventLoop::<Wake>::with_user_event()
        // Libtest runs the dedicated window fixture on a worker thread.
        .with_any_thread(cfg!(test))
        .with_msg_hook(move |msg| {
            // Skip TranslateMessage while awaiting the key after <leader> so an
            // active IME never captures it as composition text or candidates.
            // SAFETY: winit passes a valid pointer to the dequeued `MSG` for the hook duration.
            let msg = unsafe { &*(msg as *const MSG) };
            if hook_gate.should_bypass(msg.hwnd, msg.message, Instant::now()) {
                hook_gate.mark_skipped();
                // SAFETY: `msg` is a valid Win32 `MSG` pointer being dispatched on the GUI thread.
                unsafe { DispatchMessageW(msg) };
                hook_gate.clear_skipped();
                return true;
            }
            false
        })
        .build()
        .context("create winit event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = Application {
        create: Some(create),
        state: None,
        ime_gate,
        proxy: event_loop.create_proxy(),
        error: None,
    };
    let result = event_loop.run_app(&mut app);
    drop(app.state.take());
    crate::webview::finish_offline_shutdown();
    result.context("run winit event loop")?;
    app.error.map_or(Ok(()), Err)
}

pub(crate) fn hwnd(window: &Window) -> Result<HWND> {
    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        anyhow::bail!("winit did not create a Win32 window");
    };
    Ok(handle.hwnd.get() as HWND)
}

pub(crate) struct ComApartment(PhantomData<Rc<()>>);

impl ComApartment {
    pub(crate) fn new() -> windows_core::Result<Self> {
        // SAFETY: Initializes COM STA once on the GUI event-loop thread; paired with `Drop`.
        unsafe {
            windows_core::HRESULT(CoInitializeEx(
                std::ptr::null(),
                COINIT_APARTMENTTHREADED.cast_unsigned(),
            ))
            .ok()?
        };
        Ok(Self(PhantomData))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: Each instance owns one successful `CoInitializeEx` call on this thread.
        unsafe { CoUninitialize() };
    }
}

pub(crate) fn window_dpi(window: &Window) -> u32 {
    #[expect(clippy::cast_sign_loss, reason = "scale factor is non-negative")]
    let dpi = (window.scale_factor() * 96.).round() as u32;
    dpi
}

pub(crate) fn refresh_rate(monitor: Option<&winit::monitor::MonitorHandle>) -> u32 {
    monitor
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .map(|rate| rate.div_ceil(1000))
        .filter(|&rate| rate > 0)
        .unwrap_or(60)
}

pub(crate) fn monitor_interval(window: &Window) -> std::time::Duration {
    std::time::Duration::from_secs_f64(
        1. / f64::from(refresh_rate(window.current_monitor().as_ref())),
    )
}

pub(crate) fn set_acrylic(hwnd: HWND, enabled: bool) -> Result<()> {
    let backdrop = if enabled {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    // SAFETY: `hwnd` is live and the attribute pointer/size match `DWMWA_SYSTEMBACKDROP_TYPE`.
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&backdrop as *const i32).cast(),
            4,
        );
        ensure!(
            hr >= 0,
            "Desktop Acrylic requires Windows 11 build 22621 or later (DWM {hr:#x})"
        );
    }
    Ok(())
}

pub(crate) fn scaled_font_size(base: f32, step: i32, factor: f64) -> (i32, f32) {
    let base = f64::from(base);
    let min = base.min(1.);
    let max = 256.;
    let step = step.clamp(
        (min / base).log(factor).floor() as i32,
        (max / base).log(factor).ceil() as i32,
    );
    (step, (base * factor.powi(step)).clamp(min, max) as f32)
}

pub(crate) fn create_gui_window(
    event_loop: &ActiveEventLoop,
    options: &mut Options,
) -> Result<(Renderer, Window)> {
    let window_icon = Icon::from_resource(APP_ICON_RESOURCE, None).ok();
    let taskbar_icon =
        Icon::from_resource(APP_ICON_RESOURCE, Some(PhysicalSize::new(256, 256))).ok();
    let window = event_loop
        .create_window(
            Window::default_attributes()
                .with_title("laztty")
                .with_class_name("LazttyWindow")
                .with_window_icon(window_icon)
                .with_taskbar_icon(taskbar_icon)
                .with_visible(false)
                .with_decorations(!options.resize_only)
                .with_theme(Some(Theme::Dark))
                .with_cursor(CursorIcon::Text)
                .with_drag_and_drop(false)
                .with_transparent(true),
        )
        .context("create winit window")?;
    let hwnd = hwnd(&window)?;
    window.set_ime_allowed(true);
    options.apply_backdrop(Background::Opaque, |enable| set_acrylic(hwnd, enable))?;
    let dpi = window_dpi(&window);
    // SAFETY: The owned `Window` (and its `hwnd`) outlives the `Renderer`, including on error.
    let mut renderer = unsafe {
        Renderer::new(
            hwnd as isize,
            dpi,
            options.opacity,
            options.font.as_deref(),
            options.font_size,
        )?
    };
    apply_render_options(&mut renderer, options);
    let (cw, ch) = renderer.cell_size();
    let (cols, rows) = options.initial_grid;
    let terminal_width = cw * u32::from(cols) + 2 * renderer.card_inset();
    let _ = window.request_inner_size(PhysicalSize::new(
        terminal_width + renderer.sidebar_width_for(u32::MAX),
        ch * u32::from(rows) + 2 * renderer.card_inset(),
    ));
    let (w, h) = window.inner_size().into();
    renderer.resize(w, h, dpi)?;
    Ok((renderer, window))
}

pub(crate) fn apply_render_options(renderer: &mut Renderer, options: &Options) {
    renderer.set_pane_cards(options.background == Background::Acrylic);
    apply_render_palette(renderer, options);
    renderer.set_synthetic_bold(options.synthetic_bold);
    renderer.set_ligatures(options.ligatures);
    renderer.set_sidebar_columns(options.sidebar_width.unwrap_or(0));
}

/// Theme changes leave the current sidebar width, visibility and terminal grid alone.
pub(crate) fn apply_render_palette(renderer: &mut Renderer, options: &Options) {
    renderer.set_pane_focus_glow(options.palette.pane_focus_glow());
}

pub(crate) fn zoom_font(
    renderer: &mut Renderer,
    options: &Options,
    zoom: &mut i32,
    delta: Option<i32>,
    dpi: u32,
    opacity: f32,
) -> Result<bool> {
    let step = delta.map_or(0, |delta| zoom.saturating_add(delta));
    let (step, points) = scaled_font_size(options.font_size, step, options.font_zoom_factor);
    if step == *zoom {
        return Ok(false);
    }
    renderer.reconfigure(dpi, opacity, options.font.as_deref(), points)?;
    *zoom = step;
    Ok(true)
}

pub(crate) fn toggle_backdrop(
    renderer: &mut Renderer,
    options: &Options,
    hwnd: HWND,
    background: Background,
) -> Result<(Background, f32)> {
    let was_acrylic = background == Background::Acrylic;
    let next = if was_acrylic {
        (Background::Transparent, options.backdrop_toggle_opacity)
    } else {
        (Background::Acrylic, 0.)
    };
    set_acrylic(hwnd, !was_acrylic)?;
    renderer.set_background_opacity(next.1);
    Ok(next)
}

struct Application<D, F> {
    create: Option<F>,
    state: Option<Rc<D>>,
    ime_gate: Rc<LeaderImeGate>,
    proxy: EventLoopProxy<Wake>,
    error: Option<anyhow::Error>,
}

impl<D: EventDispatcher, F> Application<D, F> {
    fn dispatch(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(gui) = &mut self.state else { return };
        match gui.dispatch(event) {
            Ok((false, deadline)) => event_loop
                .set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil)),
            other => {
                self.error = other.err();
                if let Some(error) = &self.error {
                    tracing::debug!(target: "laztty::window_lifetime", reason = "dispatch_error", %error);
                }
                self.state = None;
                event_loop.exit();
            }
        }
    }
}

impl<D, F> ApplicationHandler<Wake> for Application<D, F>
where
    D: EventDispatcher,
    F: FnOnce(&ActiveEventLoop, EventLoopProxy<Wake>, Rc<LeaderImeGate>) -> Result<Rc<D>>,
{
    fn new_events(&mut self, event_loop: &ActiveEventLoop, _: StartCause) {
        self.dispatch(event_loop, WindowEvent::CheckDeadlines);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(create) = self.create.take() else {
            return;
        };
        match create(event_loop, self.proxy.clone(), Rc::clone(&self.ime_gate)) {
            Ok(state) => self.state = Some(state),
            Err(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        self.dispatch(event_loop, WindowEvent::Wake(event));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WinitEvent) {
        self.dispatch(event_loop, WindowEvent::Winit(event));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.dispatch(event_loop, WindowEvent::FlushKeyboard);
        self.dispatch(event_loop, WindowEvent::CheckDeadlines);
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.state = None;
    }
}

#[cfg(test)]
#[test]
fn configured_font_zoom_keeps_the_base_size_and_limits() {
    assert_eq!(scaled_font_size(10., 0, 1.25), (0, 10.));
    assert_eq!(scaled_font_size(10., 1, 1.25), (1, 12.5));
    assert_eq!(scaled_font_size(10., -1, 1.25), (-1, 8.));
    assert_eq!(scaled_font_size(10., i32::MAX, 1.01).1, 256.);
    assert_eq!(scaled_font_size(10., i32::MIN, 1.01).1, 1.);
}
