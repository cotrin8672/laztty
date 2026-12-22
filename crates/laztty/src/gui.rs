use crate::{
    keyboard::LeaderImeGate,
    options::{Background, Options},
};
use anyhow::{Context, Result, ensure};
use laztty_render::Renderer;
use rune_window::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::{StartCause, WindowEvent as RuneWindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    platform::windows::{EventLoopBuilderExtWindows, IconExtWindows, WindowAttributesExtWindows},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Icon, Theme, Window, WindowId},
};
use std::{cell::RefCell, marker::PhantomData, rc::Rc, time::Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Dwm::{
        DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Threading::GetCurrentThreadId,
    },
    UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, HC_ACTION, HHOOK, MSG, PM_REMOVE, SetWindowsHookExW,
        UnhookWindowsHookEx, WH_GETMESSAGE, WM_NULL, WM_SYSKEYDOWN,
    },
};

const APP_ICON_RESOURCE: u16 = 1;

#[derive(Clone, Copy)]
pub(crate) enum Wake {
    Output,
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
    MouseButtonAt(
        rune_window::event::ElementState,
        rune_window::event::MouseButton,
        POINT,
    ),
    NonClientLeave,
    /// A click released on the Maximize button reported as `HTMAXBUTTON`.
    MaximizeButton,
    Rune(RuneWindowEvent),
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
    let event_loop = EventLoop::<Wake>::with_user_event()
        // Libtest runs the dedicated window fixture on a worker thread.
        .with_any_thread(cfg!(test))
        .build()
        .context("create rune-window event loop")?;
    let message_hook = install_message_hook(Rc::clone(&ime_gate))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = Application {
        create: Some(create),
        state: None,
        ime_gate,
        proxy: event_loop.create_proxy(),
        error: None,
    };
    let result = event_loop.run_app(&mut app);
    drop(message_hook);
    drop(app.state.take());
    crate::webview::finish_offline_shutdown();
    result.context("run rune-window event loop")?;
    app.error.map_or(Ok(()), Err)
}

thread_local! {
    static MESSAGE_HOOK_GATE: RefCell<Option<Rc<LeaderImeGate>>> = const { RefCell::new(None) };
}

struct MessageHookGuard {
    hook: HHOOK,
    previous: Option<Rc<LeaderImeGate>>,
}

impl Drop for MessageHookGuard {
    fn drop(&mut self) {
        // SAFETY: `hook` was installed on this thread by `install_message_hook`.
        unsafe { UnhookWindowsHookEx(self.hook) };
        MESSAGE_HOOK_GATE.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

fn install_message_hook(gate: Rc<LeaderImeGate>) -> Result<MessageHookGuard> {
    let previous = MESSAGE_HOOK_GATE.with(|slot| slot.borrow_mut().replace(gate));
    // SAFETY: the hook is thread-local and remains installed until the guard drops.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_GETMESSAGE,
            Some(message_hook),
            std::ptr::null_mut(),
            GetCurrentThreadId(),
        )
    };
    if hook.is_null() {
        MESSAGE_HOOK_GATE.with(|slot| *slot.borrow_mut() = previous);
        anyhow::bail!(
            "install Rune message hook: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(MessageHookGuard { hook, previous })
}

unsafe extern "system" fn message_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Only a removing peek owns the message. A non-removing lookahead must not
    // dispatch or mask a queued key.
    if code == HC_ACTION as i32 && wp == PM_REMOVE as usize {
        // SAFETY: `lp` points to the live Win32 `MSG` retrieved by PeekMessage.
        let msg = unsafe { &*(lp as *mut MSG) };
        let gate = MESSAGE_HOOK_GATE.with(|slot| slot.borrow().clone());
        if let Some(gate) = gate
            && gate.should_bypass(msg.hwnd, msg.message, Instant::now())
        {
            // The marker stays set until the corresponding Rune KeyboardInput
            // event is delivered; Rune can buffer that event behind a nested pump.
            // System F4 is consumed by laztty's subclass and never reaches Rune.
            let swallowed_f4 = msg.message == WM_SYSKEYDOWN
                && msg.wParam as u16 == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F4;
            if !swallowed_f4
                && let Some(scan) = crate::keyboard::message_scancode(msg.wParam as u16, msg.lParam)
            {
                gate.mark_skipped(scan);
            }
            let dispatched = *msg;
            // SAFETY: `dispatched` is the dequeued message on this GUI thread;
            // dispatch it directly so TranslateMessage cannot feed the leader key to the IME.
            unsafe { DispatchMessageW(&dispatched) };
            // SAFETY: `lp` still points to the caller's MSG for this hook invocation.
            let msg = unsafe { &mut *(lp as *mut MSG) };
            msg.message = WM_NULL;
            msg.wParam = 0;
            msg.lParam = 0;
        }
    }
    // SAFETY: forwards the current (possibly masked) message through the hook chain.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
}

pub(crate) fn hwnd(window: &Window) -> Result<HWND> {
    let handle = window
        .window_handle()
        .map_err(|error| anyhow::anyhow!("window handle unavailable: {error:?}"))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        anyhow::bail!("rune-window did not create a Win32 window");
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

pub(crate) fn refresh_rate(monitor: Option<&rune_window::monitor::MonitorHandle>) -> u32 {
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
        .context("create rune-window window")?;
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
    let (cw, _) = renderer.cell_size();
    let (cols, rows) = options.initial_grid;
    let terminal_width = cw * u32::from(cols) + 2 * renderer.card_inset();
    let _ = window.request_inner_size(PhysicalSize::new(
        terminal_width + renderer.sidebar_width_for(u32::MAX),
        renderer.initial_client_height(rows) + 2 * renderer.card_inset(),
    ));
    let (w, h) = window.inner_size().into();
    renderer.resize(w, h, dpi)?;
    Ok((renderer, window))
}

pub(crate) fn apply_render_options(renderer: &mut Renderer, options: &Options) {
    renderer.set_pane_cards(options.background == Background::Acrylic);
    renderer.set_pane_focus_glow(options.palette.pane_focus_glow());
    renderer.set_synthetic_bold(options.synthetic_bold);
    renderer.set_sidebar_columns(options.status_line.tab_max_width.get());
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

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: RuneWindowEvent) {
        self.dispatch(event_loop, WindowEvent::Rune(event));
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

#[cfg(test)]
mod message_hook_tests {
    use super::*;
    use std::cell::Cell;
    use windows_sys::Win32::{
        Foundation::{HINSTANCE, HWND},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{VK_A, VK_F4, VK_RIGHT},
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostMessageW,
                RegisterClassW, TranslateMessage, UnregisterClassW, WM_CHAR, WM_KEYDOWN,
                WM_SYSKEYDOWN, WNDCLASSW,
            },
        },
    };

    thread_local! {
        static KEY_DOWNS: Cell<usize> = const { Cell::new(0) };
        static CHARS: Cell<usize> = const { Cell::new(0) };
        static SKIPPED_DURING_DISPATCH: Cell<bool> = const { Cell::new(false) };
    }

    const KEY_LPARAM: LPARAM = 0x001e_0001;

    unsafe extern "system" fn probe_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
            KEY_DOWNS.with(|count| count.set(count.get() + 1));
            let skipped = MESSAGE_HOOK_GATE.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|gate| gate.skipped_pending())
            });
            SKIPPED_DURING_DISPATCH.with(|value| value.set(skipped));
        } else if msg == WM_CHAR {
            CHARS.with(|count| count.set(count.get() + 1));
        }
        // SAFETY: forwards the unmodified message to the default window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    fn probe_window(class_name: &str) -> HWND {
        let class: Vec<u16> = class_name.encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "message hook probe".encode_utf16().chain(Some(0)).collect();
        // SAFETY: class and title are NUL-terminated UTF-16 strings live for the call.
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(std::ptr::null());
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(probe_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            let atom = RegisterClassW(&class);
            assert_ne!(atom, 0, "register probe window class");
            let hwnd = CreateWindowExW(
                0,
                class.lpszClassName,
                title.as_ptr(),
                0,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "create probe window");
            hwnd
        }
    }

    fn wait_message(hwnd: HWND, min: u32, max: u32, remove: u32) -> MSG {
        let mut msg = MSG::default();
        for _ in 0..100 {
            // SAFETY: `hwnd` is live and `msg` is a valid output buffer.
            if unsafe { PeekMessageW(&mut msg, hwnd, min, max, remove) } != 0 {
                return msg;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("PeekMessage did not retrieve message {min}..={max}");
    }

    fn drain_characters(hwnd: HWND) -> usize {
        let mut chars = CHARS.with(Cell::get);
        let mut msg = MSG::default();
        // SAFETY: `hwnd` is live and `msg` is a valid output buffer.
        while unsafe { PeekMessageW(&mut msg, hwnd, WM_CHAR, WM_CHAR, PM_REMOVE) } != 0 {
            // SAFETY: `msg` is the retrieved window message.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            chars = CHARS.with(Cell::get);
        }
        chars
    }

    fn destroy_window(hwnd: HWND, class_name: &str) {
        // SAFETY: matching teardown for the probe window and its class.
        unsafe {
            DestroyWindow(hwnd);
            let class: Vec<u16> = class_name.encode_utf16().chain(Some(0)).collect();
            UnregisterClassW(class.as_ptr(), GetModuleHandleW(std::ptr::null()));
        }
    }

    #[test]
    fn leader_gate_dispatches_keydown_once_without_translation() {
        KEY_DOWNS.with(|count| count.set(0));
        CHARS.with(|count| count.set(0));
        SKIPPED_DURING_DISPATCH.with(|value| value.set(false));
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyMessageHookProbe");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is a live window created on this thread.
        unsafe {
            assert_ne!(PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, KEY_LPARAM), 0);
            // Non-removing lookahead must neither dispatch nor mask the key.
            let peeked = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE);
            assert_eq!(peeked.message, WM_KEYDOWN);
            assert_eq!(KEY_DOWNS.with(Cell::get), 0);

            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            assert_eq!(KEY_DOWNS.with(Cell::get), 1);
            assert!(SKIPPED_DURING_DISPATCH.with(Cell::get));
            assert_eq!(drain_characters(hwnd), 0);
        }
        // The marker must survive until Rune delivers the matching KeyboardInput.
        assert!(gate.skipped_pending());
        assert!(gate.take_skipped(0x1e));
        assert!(!gate.take_skipped(0x1e));
        drop(guard);
        destroy_window(hwnd, "LazttyMessageHookProbe");
    }

    #[test]
    fn swallowed_system_f4_keeps_the_skip_marker_clear() {
        KEY_DOWNS.with(|count| count.set(0));
        SKIPPED_DURING_DISPATCH.with(|value| value.set(false));
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyMessageHookProbeAltF4");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is a live window created on this thread.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_SYSKEYDOWN, VK_F4 as usize, 0x003e_0001),
                0
            );
            let msg = wait_message(hwnd, WM_SYSKEYDOWN, WM_SYSKEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
            assert_eq!(KEY_DOWNS.with(Cell::get), 1);
            assert!(!SKIPPED_DURING_DISPATCH.with(Cell::get));
        }
        assert!(!gate.skipped_pending());
        drop(guard);
        destroy_window(hwnd, "LazttyMessageHookProbeAltF4");
    }

    #[test]
    fn non_leader_keydown_still_translates_to_a_character() {
        KEY_DOWNS.with(|count| count.set(0));
        CHARS.with(|count| count.set(0));
        SKIPPED_DURING_DISPATCH.with(|value| value.set(false));
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyMessageHookProbePlain");
        gate.bind(hwnd);
        gate.sync(None, false);
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is a live window created on this thread.
        unsafe {
            assert_ne!(PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, KEY_LPARAM), 0);
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_KEYDOWN);
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            assert_eq!(KEY_DOWNS.with(Cell::get), 1);
            assert_eq!(drain_characters(hwnd), 1);
        }
        assert!(!gate.skipped_pending());
        drop(guard);
        destroy_window(hwnd, "LazttyMessageHookProbePlain");
    }

    fn rune_scan(code: rune_window::keyboard::KeyCode) -> u32 {
        use rune_window::{keyboard::PhysicalKey, platform::scancode::PhysicalKeyExtScancode};
        PhysicalKey::Code(code)
            .to_scancode()
            .expect("Rune scancode")
    }

    #[test]
    fn non_f4_system_keydown_marks_the_rune_scancode() {
        KEY_DOWNS.with(|count| count.set(0));
        CHARS.with(|count| count.set(0));
        SKIPPED_DURING_DISPATCH.with(|value| value.set(false));
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyHookSysKey");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is a live window on this thread.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_SYSKEYDOWN, VK_A as usize, KEY_LPARAM),
                0
            );
            let msg = wait_message(hwnd, WM_SYSKEYDOWN, WM_SYSKEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
        }
        assert_eq!(KEY_DOWNS.with(Cell::get), 1);
        assert!(SKIPPED_DURING_DISPATCH.with(Cell::get));
        drop(guard);
        assert!(gate.take_skipped(rune_scan(rune_window::keyboard::KeyCode::KeyA)));
        destroy_window(hwnd, "LazttyHookSysKey");
    }

    #[test]
    fn conflicting_synthetic_scan_does_not_steal_a_later_keys_marker() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_B,
        };
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyHookConflictingScan");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // Use this GUI thread's layout rather than assuming US/JIS scan positions.
        // SAFETY: Win32 maps scalar VKs; the probe is live on this thread.
        let (a, b) = unsafe {
            let a = MapVirtualKeyW(u32::from(VK_A), MAPVK_VK_TO_VSC_EX);
            let b = MapVirtualKeyW(u32::from(VK_B), MAPVK_VK_TO_VSC_EX);
            assert!(a != 0 && b != 0 && a != b);
            assert_ne!(
                PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, ((b << 16) | 1) as LPARAM),
                0
            );
            assert_eq!(
                wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE).message,
                WM_NULL
            );
            (a, b)
        };
        assert!(gate.take_skipped(a), "Rune emits the physical key for VK_A");
        assert!(
            !gate.take_skipped(b),
            "the following real B must be translated"
        );
        drop(guard);
        destroy_window(hwnd, "LazttyHookConflictingScan");
    }

    #[test]
    fn plain_keydown_f4_is_marked_unlike_system_f4() {
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyHookPlainF4");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is live on this thread.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_KEYDOWN, VK_F4 as usize, 0x003e_0001),
                0
            );
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
        }
        drop(guard);
        assert!(gate.take_skipped(rune_scan(rune_window::keyboard::KeyCode::F4)));
        destroy_window(hwnd, "LazttyHookPlainF4");
    }

    #[test]
    fn extended_and_unmapped_scan_messages_match_rune_scancodes() {
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyHookScan");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` is live; the hook owns PM_REMOVE and the marker queue.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_KEYDOWN, VK_RIGHT as usize, 0x014d_0001),
                0
            );
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
        }
        assert!(gate.take_skipped(rune_scan(rune_window::keyboard::KeyCode::ArrowRight)));
        // SAFETY: same thread-local probe window; scan bits deliberately zero.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_KEYDOWN, VK_RIGHT as usize, 0x0100_0001),
                0
            );
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
        }
        drop(guard);
        // With no physical scan Rune takes the active layout's VK mapping as-is.
        // Some Japanese layouts return the numpad scan (0x4d), not E0 4d.
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
        // SAFETY: both arguments are scalar layout-query values.
        let mapped = unsafe { MapVirtualKeyW(u32::from(VK_RIGHT), MAPVK_VK_TO_VSC_EX) };
        assert_ne!(mapped, 0);
        assert!(gate.take_skipped(mapped));
        // A non-extended raw-zero message must still map to the unextended scan.
        let guard2 = install_message_hook(Rc::clone(&gate)).expect("reinstall hook");
        // SAFETY: same thread-local probe window.
        unsafe {
            assert_ne!(
                PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, 0x0000_0001),
                0
            );
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_NULL);
        }
        drop(guard2);
        assert!(gate.take_skipped(rune_scan(rune_window::keyboard::KeyCode::KeyA)));
        destroy_window(hwnd, "LazttyHookScan");
    }

    #[test]
    fn webview_focus_and_guard_drop_prevent_marking() {
        let gate = Rc::new(LeaderImeGate::default());
        let hwnd = probe_window("LazttyHookGuard");
        gate.bind(hwnd);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            true,
        );
        let guard = install_message_hook(Rc::clone(&gate)).expect("install hook");
        // SAFETY: `hwnd` lives on this thread.
        unsafe {
            assert_ne!(PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, KEY_LPARAM), 0);
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_KEYDOWN, "focused WebView must pass through");
        }
        drop(guard);
        gate.sync(
            Some(Instant::now() + std::time::Duration::from_secs(10)),
            false,
        );
        // SAFETY: no hook remains installed, so the message is delivered untouched.
        unsafe {
            assert_ne!(PostMessageW(hwnd, WM_KEYDOWN, VK_A as usize, KEY_LPARAM), 0);
            let msg = wait_message(hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
            assert_eq!(msg.message, WM_KEYDOWN);
        }
        assert!(!gate.skipped_pending());
        destroy_window(hwnd, "LazttyHookGuard");
    }
}
