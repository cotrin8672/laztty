//! Windows-only local experiment. Never accept external HTML or APC here.
mod gpu;
use cef::*;
use gpu::{HEIGHT, WIDTH};
use std::{
    cell::Cell,
    ptr,
    time::{Duration, Instant},
};

const PAGE: &str = concat!(
    "data:text/html,<body style='margin:0;background:%23112233'>",
    "<script>onclick=e=>{if(e.clientX===200&&e.clientY===300)",
    "document.body.style.background='%23445566'}</script>"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Waiting,
    Ready,
    Clicked,
    Verified,
    Failed,
    Closed,
}

// Single-threaded pump. Render and lifetime callbacks run on this UI thread.
thread_local! {
    static DEVICE: std::cell::OnceCell<gpu::Probe> = const { std::cell::OnceCell::new() };
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Waiting) };
    static SHARED: Cell<bool> = const { Cell::new(false) };
}

fn observe(shared: bool, read: impl FnOnce(&gpu::Probe) -> Result<[u8; 4], String>) {
    if !matches!(PHASE.get(), Phase::Waiting | Phase::Clicked) {
        return;
    }
    if shared != SHARED.get() {
        eprintln!("unexpected paint callback, shared={shared}");
        PHASE.set(Phase::Failed);
        return;
    }
    let result =
        DEVICE.with(|device| read(device.get().expect("initialized before browser creation")));
    match result {
        Ok(pixel) => {
            println!("shared={shared} BGRA={pixel:?} hole=transparent");
            match (PHASE.get(), pixel) {
                (Phase::Waiting, [51, 34, 17, 255]) => PHASE.set(Phase::Ready),
                (Phase::Clicked, [102, 85, 68, 255]) => PHASE.set(Phase::Verified),
                _ => {}
            }
        }
        Err(message) => {
            eprintln!("{message}");
            PHASE.set(Phase::Failed);
        }
    }
}

wrap_render_handler! {
    struct Paint;
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                rect.width = WIDTH as i32;
                rect.height = HEIGHT as i32;
            }
        }
        fn on_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType,
            _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if kind != PaintElementType::VIEW || buffer.is_null()
                || (width, height) != (WIDTH as i32, HEIGHT as i32) { return; }
            // SAFETY: CEF supplies the complete BGRA view until this callback returns.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, (WIDTH * HEIGHT * 4) as usize) };
            observe(false, |probe| probe.cpu(pixels));
        }
        fn on_accelerated_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType,
            _dirty: Option<&[Rect]>, info: Option<&AcceleratedPaintInfo>) {
            if kind == PaintElementType::VIEW && let Some(info) = info {
                observe(true, |probe| probe.shared(info.shared_texture_handle));
            }
        }
    }
}
wrap_life_span_handler! {
    struct Life;
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) { PHASE.set(Phase::Closed); }
    }
}
wrap_client! {
    struct ProbeClient;
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(Paint::new()) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(Life::new()) }
    }
}

fn pump_until(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() && start.elapsed() < Duration::from_secs(10) {
        do_message_loop_work();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn main() {
    // Chromium can keep profile files open until process exit. Let the parent
    // own cleanup, including when a check fails in the browser process.
    if std::env::args().skip(1).all(|arg| arg == "--shared") {
        let profile = std::env::temp_dir().join(format!("laztty-osr-{}", std::process::id()));
        std::fs::create_dir(&profile).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--probe")
            .args(std::env::args().skip(1))
            .current_dir(&profile)
            .status();
        std::fs::remove_dir_all(&profile).unwrap();
        std::process::exit(status.unwrap().code().unwrap_or(1));
    }
    let args = args::Args::new();
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let code = execute_process(Some(args.as_main_args()), None, ptr::null_mut());
    if code >= 0 {
        std::process::exit(code)
    }
    let shared = std::env::args().any(|arg| arg == "--shared");
    SHARED.set(shared);
    DEVICE.with(|device| {
        device.get_or_init(gpu::Probe::new);
    });
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--probe"));
    let profile = std::env::current_dir().unwrap();
    let settings = Settings {
        // This standalone test only loads PAGE. Not a sandbox for terminal content.
        no_sandbox: 1,
        command_line_args_disabled: 1,
        windowless_rendering_enabled: 1,
        root_cache_path: profile.to_str().unwrap().into(),
        ..Default::default()
    };
    assert_eq!(
        initialize(
            Some(args.as_main_args()),
            Some(&settings),
            None,
            ptr::null_mut()
        ),
        1
    );
    let window = WindowInfo {
        windowless_rendering_enabled: 1,
        shared_texture_enabled: shared.into(),
        ..Default::default()
    };
    let browser = browser_host_create_browser_sync(
        Some(&window),
        Some(&mut ProbeClient::new()),
        Some(&PAGE.into()),
        Some(&BrowserSettings::default()),
        None,
        None,
    )
    .expect("create browser");
    let host = browser.host().unwrap();
    pump_until(|| PHASE.get() != Phase::Waiting);
    if PHASE.get() == Phase::Ready {
        PHASE.set(Phase::Clicked);
        let event = MouseEvent {
            x: 200,
            y: 300,
            modifiers: 0,
        };
        host.set_focus(1);
        host.send_mouse_move_event(Some(&event), 0);
        for up in [0, 1] {
            host.send_mouse_click_event(Some(&event), MouseButtonType::LEFT, up, 1);
        }
        pump_until(|| PHASE.get() != Phase::Clicked);
    }
    let result = PHASE.get();
    host.close_browser(1);
    pump_until(|| PHASE.get() == Phase::Closed);
    assert_eq!(PHASE.get(), Phase::Closed);
    drop(host);
    drop(browser);
    shutdown();
    assert_eq!(result, Phase::Verified);
}
