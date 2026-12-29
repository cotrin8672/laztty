use super::AttachedWindow;
use crate::config::{PollOutcome, ShellHandlers};
use laztty_render::{
    Color, TextStyle, UiPlacement, UiPointer, UiPointerResult, UiState, col, text,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::POINT;

pub(super) struct SidebarShared {
    pub handlers: ShellHandlers,
    pub failures: u8,
    pub disabled: bool,
    pub error: Option<String>,
    pub renders: u64,
    pub config_path: Option<PathBuf>,
    pub retry: Option<Instant>,
}

struct SidebarHost {
    shared: Rc<RefCell<SidebarShared>>,
}

impl SidebarHost {
    fn ui_state(shared: Rc<RefCell<SidebarShared>>) -> UiState {
        UiState::new(SidebarHost { shared }, |state, _| render_sidebar(state))
    }
}

fn error_el(message: &str) -> laztty_render::El {
    let mut root = col().w_full().h_full().padding(8.0).gap(4.0).child(
        text("Sidebar render failed")
            .font(TextStyle::new(12.0, 400.0))
            .color(Color::srgb_u8(243, 139, 168)),
    );
    for line in message.lines().take(10) {
        root = root.child(
            text(line.to_owned())
                .font(TextStyle::new(11.0, 400.0))
                .color(Color::srgb_u8(230, 232, 235)),
        );
    }
    root
}

fn render_sidebar(state: &UiState) -> laztty_render::El {
    let host = state.host::<SidebarHost>();
    let (handlers, disabled, error) = {
        let shared = host.shared.borrow();
        (
            shared.handlers.clone(),
            shared.disabled,
            shared.error.clone(),
        )
    };
    if disabled {
        return error_el(error.as_deref().unwrap_or("Sidebar rendering stopped"));
    }
    if handlers.script_fatal() {
        return laztty_render::col();
    }
    host.shared.borrow_mut().renders += 1;
    let outcome = handlers.render_sidebar_with_media(&state.media);
    if let Some(key) = outcome.scroll {
        state.request_scroll_into_view(key);
    }
    if let Some(message) = outcome.error {
        state.media.discard_frame();
        let mut shared = host.shared.borrow_mut();
        if outcome.fatal {
            shared.failures = shared.failures.saturating_add(1);
            match retry_delay(shared.failures) {
                Some(delay) => shared.retry = Some(Instant::now() + delay),
                None => {
                    shared.disabled = true;
                    shared.retry = None;
                }
            }
        }
        let message = if shared.disabled {
            format!(
                "Sidebar rendering stopped after 3 failures. Save the configuration to retry.\n{message}"
            )
        } else {
            message
        };
        shared.error = Some(message.clone());
        return error_el(&message);
    }
    {
        let mut shared = host.shared.borrow_mut();
        shared.failures = 0;
        shared.error = None;
        shared.retry = None;
    }
    outcome.el.unwrap_or_else(laztty_render::col)
}

fn retry_delay(failures: u8) -> Option<Duration> {
    if failures >= 3 {
        None
    } else if failures >= 2 {
        Some(Duration::from_secs(1))
    } else {
        Some(Duration::ZERO)
    }
}

fn poll_ui_callback(
    handlers: &ShellHandlers,
    before_calls: u64,
    before_renders: u64,
    after_calls: u64,
    after_renders: u64,
) -> Option<PollOutcome> {
    let rendered = after_renders.saturating_sub(before_renders);
    (after_calls > before_calls.saturating_add(rendered)).then(|| handlers.poll(Instant::now()))
}

fn poll_ui_continuation(
    handlers: &ShellHandlers,
    before_calls: u64,
    before_renders: u64,
    after_calls: u64,
    after_renders: u64,
    fatal: bool,
) -> Option<PollOutcome> {
    if fatal {
        return None;
    }
    poll_ui_callback(
        handlers,
        before_calls,
        before_renders,
        after_calls,
        after_renders,
    )
}

impl AttachedWindow {
    pub(super) fn sync_sidebar_config(&mut self, reset: bool) {
        {
            let mut shared = self.sidebar_shared.borrow_mut();
            shared.handlers = self.options.shell_handlers.clone();
            shared.config_path = self.options.config_path.clone();
            if reset {
                shared.failures = 0;
                shared.disabled = false;
                shared.error = None;
                shared.retry = None;
            }
        }
        self.sidebar_active = self.options.sidebar_width.is_some()
            && self.options.shell_handlers.sidebar_render().is_some();
        if self.sidebar_active {
            let state = SidebarHost::ui_state(Rc::clone(&self.sidebar_shared));
            self.visual.renderer.set_ui(Some(state));
            self.visual
                .renderer
                .set_ui_reduced_motion(!self.animations_enabled);
            self.place_sidebar_ui();
        } else {
            self.cancel_ui_pointer_state();
            self.visual.renderer.set_ui(None);
            self.visual.renderer.place_ui(None);
        }
    }

    pub(super) fn mark_sidebar_dirty(&mut self) {
        if self.sidebar_active {
            self.visual.renderer.update_ui(|_, _| true);
            self.window.request_redraw();
        }
    }

    pub(super) fn hide_sidebar_ui(&mut self) {
        self.cancel_ui_pointer_state();
        self.visual.renderer.place_ui(None);
    }

    pub(super) fn place_sidebar_ui(&mut self) {
        if !self.sidebar_active {
            self.hide_sidebar_ui();
            return;
        }
        let width = self.visual.renderer.sidebar_width_for(self.size.0);
        if width == 0 || self.size.1 == 0 {
            self.hide_sidebar_ui();
            return;
        }
        let scale = self.size.2 as f32 / 96.0;
        self.visual.renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, width, self.size.1],
            scale,
        }));
    }

    pub(super) fn sidebar_retry_at(&self) -> Option<Instant> {
        self.sidebar_shared.borrow().retry
    }

    pub(super) fn poll_sidebar_retry(&mut self, now: Instant) {
        let due = self
            .sidebar_shared
            .borrow()
            .retry
            .is_some_and(|at| now >= at);
        if due {
            self.sidebar_shared.borrow_mut().retry = None;
            self.mark_sidebar_dirty();
        }
    }

    pub(super) fn sidebar_contains(&self, point: POINT) -> bool {
        if !self.sidebar_active || self.size.1 == 0 {
            return false;
        }
        let width = self.visual.renderer.sidebar_width_for(self.size.0);
        point.x >= 0
            && u32::try_from(point.x).is_ok_and(|x| x < width)
            && point.y >= 0
            && u32::try_from(point.y).is_ok_and(|y| y < self.size.1)
    }

    pub(super) fn dispatch_ui_pointer(&mut self, event: UiPointer) -> UiPointerResult {
        if let Err(error) = self.options.shell_handlers.rebuild() {
            self.show_notice(format!("TypeScript configuration rebuild: {error:#}"));
            return UiPointerResult::default();
        }
        let before_calls = self.options.shell_handlers.vm_calls();
        let before_renders = self.sidebar_shared.borrow().renders;
        let guard = self.options.shell_handlers.callback_guard();
        let result = self.visual.renderer.ui_pointer(event);
        drop(guard);
        let errors = self.options.shell_handlers.take_callback_errors();
        for error in errors {
            self.show_notice(format!("TypeScript UI callback: {error}"));
        }
        let fatal = self.options.shell_handlers.take_ui_fatal();
        if fatal {
            self.show_notice("TypeScript UI callback stopped by the time or memory limit");
            self.mark_sidebar_dirty();
        }
        if result.consumed {
            self.run_script_pending(None);
            let after_calls = self.options.shell_handlers.vm_calls();
            let after_renders = self.sidebar_shared.borrow().renders;
            if let Some(outcome) = poll_ui_continuation(
                &self.options.shell_handlers,
                before_calls,
                before_renders,
                after_calls,
                after_renders,
                fatal,
            ) {
                self.apply_script_poll(outcome);
                self.mark_sidebar_dirty();
            }
            self.window.request_redraw();
            // A callback can close the sidebar and cancel capture during dispatch.
            if !self.sidebar_active || self.visual.renderer.sidebar_width_for(self.size.0) == 0 {
                return UiPointerResult::default();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(source: &str) -> Rc<RefCell<SidebarShared>> {
        let cfg = crate::config::evaluate(Path::new("/tmp/sidebar.tsx"), source).unwrap();
        Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: None,
        }))
    }

    #[test]
    fn repeated_fatal_sidebar_failures_disable_rendering_until_reload() {
        let shared = shared(
            "import { config } from \"laztty\";\nconfig({ sidebar: { render: () => { while (true) {} } } });",
        );
        let state = SidebarHost::ui_state(Rc::clone(&shared));
        let _ = render_sidebar(&state);
        assert!(
            shared.borrow().retry.is_some_and(|at| at <= Instant::now()),
            "first retry is immediate"
        );
        let _ = render_sidebar(&state);
        assert!(
            shared
                .borrow()
                .retry
                .is_some_and(|at| at > Instant::now() + Duration::from_millis(900)),
            "later retries wait a second"
        );
        let _ = render_sidebar(&state);
        assert!(shared.borrow().disabled);
        assert_eq!(shared.borrow().renders, 3);
        let _ = render_sidebar(&state);
        assert_eq!(
            shared.borrow().renders,
            3,
            "disabled sidebar must not enter JS"
        );
        assert!(
            shared
                .borrow()
                .error
                .as_deref()
                .unwrap()
                .contains("stopped after 3")
        );
    }

    use std::path::Path;

    fn blank_frame(cols: u16, rows: u16) -> laztty_terminal_api::Frame {
        let bg = laztty_terminal_api::Rgb {
            r: 19,
            g: 23,
            b: 31,
        };
        let fg = laztty_terminal_api::Rgb {
            r: 216,
            g: 224,
            b: 236,
        };
        laztty_terminal_api::Frame {
            selection: Vec::new(),
            cursor_fg: bg,
            cursor_bg: fg,
            cursor_border: fg,
            cols,
            rows,
            cells: std::sync::Arc::new(vec![
                laztty_terminal_api::Cell::blank(fg, bg, true);
                usize::from(cols) * usize::from(rows)
            ]),
            preceding: None,
            cursor: None,
            extra_cursors: Vec::new(),
            input_position: None,
            title: String::new(),
            user_vars: Default::default(),
            directory: None,
            progress: None,
            scroll_offset: 0,
            scroll_fraction: 0.0,
            default_fg: fg,
            default_bg: bg,
            modes: Default::default(),
            webviews: Vec::new(),
            images: Vec::new(),
            sized_text: Vec::new(),
            row_delta: None,
            next_image_frame: None,
        }
    }

    fn save_png(
        renderer: &mut laztty_render::Renderer,
        frame: &laztty_terminal_api::Frame,
        name: &str,
        (width, height): (u32, u32),
    ) {
        let Some(directory) = std::env::var_os("LAZTTY_SIDEBAR_PNG_DIR") else {
            return;
        };
        let pixels = renderer.render_rgba(frame).unwrap();
        let image = image::RgbaImage::from_raw(width, height, pixels).unwrap();
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        image.save(directory.join(name)).unwrap();
    }

    fn demo_view() -> crate::config::ScriptView {
        let mut tabs = Vec::new();
        let specs = [
            ("nu", "C:/work/laztty", None, None, None),
            (
                "cargo",
                "C:/work/laztty",
                None,
                Some("Compiling 42%"),
                Some(("normal", Some(42))),
            ),
            ("nvim", "C:/work/guide", None, None, None),
            (
                "ssh",
                "C:/work/remote",
                Some("lab.example"),
                Some("Running tests"),
                None,
            ),
            (
                "git",
                "C:/work/laztty",
                None,
                Some("Failed"),
                Some(("error", None)),
            ),
            ("pwsh", "C:/work/scripts", None, None, None),
        ];
        for (index, (program, cwd, ssh, status, progress)) in specs.into_iter().enumerate() {
            tabs.push(crate::config::ScriptTab {
                id: index as u64 + 1,
                index,
                active: index == 2,
                title: program.to_string(),
                cwd: cwd.into(),
                program: program.into(),
                ssh_host: ssh.map(str::to_owned),
                status: status.map(str::to_owned),
                progress: progress
                    .map(|(state, percent)| crate::config::ScriptProgress { state, percent }),
            });
        }
        crate::config::ScriptView {
            session_name: "work".into(),
            tabs,
            active_tab: Some(2),
            active_pane: None,
            focused: true,
            cols: 80,
            rows: 25,
        }
    }

    fn render_sidebar_png(source: &str, file: &str, view: crate::config::ScriptView) {
        let cfg = crate::config::evaluate(Path::new("/tmp/sidebar-preview.tsx"), source).unwrap();
        let shared = Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: None,
        }));
        cfg.shell_handlers.set_view(view);
        let (width, height) = (960_u32, 600_u32);
        let mut renderer =
            laztty_render::Renderer::new_offscreen(width, height, 144, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(24);
        let sidebar = renderer.sidebar_width_for(width);
        assert!(sidebar > 0);
        renderer.set_ui(Some(SidebarHost::ui_state(Rc::clone(&shared))));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, sidebar, height],
            scale: 1.5,
        }));
        let (cw, ch) = renderer.cell_size();
        let cols = u16::try_from((width - sidebar) / cw).unwrap();
        let rows = u16::try_from(height / ch).unwrap();
        let frame = blank_frame(cols, rows);
        if std::env::var_os("LAZTTY_SIDEBAR_PNG_DIR").is_some() {
            save_png(&mut renderer, &frame, file, (width, height));
        } else {
            let _ = renderer.render_rgba(&frame).unwrap();
        }
        assert!(shared.borrow().renders >= 1);
        assert!(
            shared.borrow().error.is_none(),
            "{:?}",
            shared.borrow().error
        );
    }

    #[test]
    fn default_sidebar_and_usage_meter_render_preview_pngs() {
        render_sidebar_png(
            r#"
import { config } from "laztty";
import { DefaultSidebar } from "laztty/defaults";
config({ script: { timeLimit: 1000 }, sidebar: { width: 24, render: DefaultSidebar } });
"#,
            "default-sidebar.png",
            demo_view(),
        );
        render_sidebar_png(
            r##"
import { config, exec, tabs } from "laztty";

let percent = 62;

async function refresh() {
  const result = await exec(["my-usage", "--json"]).catch(() => undefined);
  if (result?.code === 0) percent = JSON.parse(result.stdout).percent;
}

refresh();
setInterval(refresh, 60_000);

const UsageMeter = () => (
  <col w="full" gap={4}>
    <text size={11} color="#7f849c">使用量</text>
    <box w="full" h={8} radius={4} fill="#313244">
      <box w={`${percent}%`} h="full" radius={4} fill="#89b4fa" />
    </box>
  </col>
);

const Sidebar = () => (
  <col w="full" h="full" pad={10} gap={8}>
    <col w="full" grow={1} gap={4} scrollY>
      {tabs.list().map((tab) => (
        <row key={tab.id} w="full" h={32} px={10} radius={8} align="center"
          fill={tab.active ? "#e6e8eb1a" : undefined} hover="#e6e8eb0d"
          onPress={() => tab.activate()}>
          <text size={12} color="#e6e8eb" truncate>{tab.title || tab.program}</text>
        </row>
      ))}
    </col>
    <UsageMeter />
  </col>
);

config({ script: { timeLimit: 1000 }, sidebar: { width: 24, render: Sidebar } });
"##,
            "usage-meter.png",
            demo_view(),
        );
    }

    fn many_tabs_view(count: usize, active: usize) -> crate::config::ScriptView {
        let mut tabs = Vec::new();
        for index in 0..count {
            let program = if index % 3 == 0 { "nu" } else { "cargo" };
            let ssh = (index == active || index % 7 == 0).then(|| format!("host{}", index % 4));
            let status = (index % 2 == 0)
                .then(|| if index % 4 == 0 { "Failed" } else { "Running" }.to_owned());
            let progress = (index % 5 == 0).then_some(crate::config::ScriptProgress {
                state: if index % 10 == 0 { "paused" } else { "normal" },
                percent: Some(30),
            });
            tabs.push(crate::config::ScriptTab {
                id: index as u64 + 100,
                index,
                active: index == active,
                title: program.into(),
                cwd: "C:/work/laztty".into(),
                program: program.into(),
                ssh_host: ssh,
                status,
                progress,
            });
        }
        crate::config::ScriptView {
            session_name: "many".into(),
            tabs,
            active_tab: Some(active),
            active_pane: None,
            focused: true,
            cols: 80,
            rows: 25,
        }
    }

    #[test]
    fn default_sidebar_scrolls_many_tabs_to_the_active_one() {
        render_sidebar_png(
            r#"
import { config } from "laztty";
import { DefaultSidebar } from "laztty/defaults";
config({ script: { timeLimit: 1000 }, sidebar: { width: 24, render: DefaultSidebar } });
"#,
            "default-sidebar-many.png",
            many_tabs_view(40, 30),
        );
    }

    #[test]
    fn sidebar_jsx_renders_and_on_press_queues_its_action() {
        let source = r#"
import { action, config, tabs } from "laztty";
let clicks = 0;
config({
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="btn" w="full" h={30} onPress={() => { clicks += 1; return action.newTab(); }}>
          <text>{tabs.list().length ? tabs.list()[0].title : "empty"}</text>
        </row>
      </col>
    ),
  },
});
"#;
        let cfg = crate::config::evaluate(Path::new("/tmp/press-sidebar.tsx"), source).unwrap();
        let shared = Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: None,
        }));
        let view = crate::config::ScriptView {
            session_name: "test".into(),
            tabs: vec![crate::config::ScriptTab {
                id: 1,
                index: 0,
                active: true,
                title: "shell".into(),
                cwd: "C:/work".into(),
                program: "nu".into(),
                ssh_host: None,
                status: None,
                progress: None,
            }],
            active_tab: Some(0),
            active_pane: None,
            focused: true,
            cols: 80,
            rows: 25,
        };
        cfg.shell_handlers.set_view(view);
        let mut renderer =
            laztty_render::Renderer::new_offscreen(640, 480, 144, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(24);
        let width = renderer.sidebar_width_for(640);
        assert!(width > 0);
        renderer.set_ui(Some(SidebarHost::ui_state(Rc::clone(&shared))));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, width, 480],
            scale: 1.5,
        }));
        let frame = blank_frame(60, 20);
        let _ = renderer.render_rgba(&frame).unwrap();
        assert_eq!(shared.borrow().renders, 1);
        for _ in 0..3 {
            let _ = renderer.render_rgba(&frame).unwrap();
        }
        assert_eq!(
            shared.borrow().renders,
            1,
            "unchanged frames must not run JS"
        );
        assert!(renderer.update_ui(|_, _| true));
        let _ = renderer.render_rgba(&frame).unwrap();
        assert_eq!(shared.borrow().renders, 2, "dirty state reruns JS once");
        let _ = renderer.render_rgba(&frame).unwrap();
        assert_eq!(shared.borrow().renders, 2);
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let actions = cfg.shell_handlers.take_pending_actions();
        assert!(matches!(
            actions.as_slice(),
            [crate::config::Action::SpawnTab]
        ));
    }

    fn render_sidebar_renderer(
        source: &str,
        view: crate::config::ScriptView,
    ) -> (
        crate::config::Config,
        Rc<RefCell<SidebarShared>>,
        laztty_render::Renderer,
        laztty_terminal_api::Frame,
    ) {
        let cfg = crate::config::evaluate(Path::new("/tmp/callback-sidebar.tsx"), source).unwrap();
        let shared = Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: None,
        }));
        cfg.shell_handlers.set_view(view);
        let mut renderer =
            laztty_render::Renderer::new_offscreen(640, 480, 144, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(24);
        let width = renderer.sidebar_width_for(640);
        renderer.set_ui(Some(SidebarHost::ui_state(Rc::clone(&shared))));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, width, 480],
            scale: 1.5,
        }));
        let frame = blank_frame(60, 20);
        let _ = renderer.render_rgba(&frame).unwrap();
        (cfg, shared, renderer, frame)
    }

    #[test]
    fn sidebar_media_draws_at_150_percent_and_handles_presses() {
        let (cfg, shared, mut renderer, frame) =
            render_sidebar_renderer(include_str!("sidebar_media.tsx"), demo_view());
        let deadline = Instant::now() + Duration::from_secs(5);
        let pixels = loop {
            let pixels = renderer.render_rgba(&frame).unwrap();
            assert!(
                shared.borrow().error.is_none(),
                "{:?}",
                shared.borrow().error
            );
            if (pixels[(90 * 640 + 16) * 4 + 1] > 200 && pixels[(54 * 640 + 27) * 4 + 2] > 200)
                || Instant::now() >= deadline
            {
                break pixels;
            }
            std::thread::yield_now();
        };
        if std::env::var_os("LAZTTY_SIDEBAR_PNG_DIR").is_some() {
            save_png(&mut renderer, &frame, "media.png", (640, 480));
        }
        for (x, y, channel) in [
            (16, 16, 0),
            (9, 54, 0),
            (27, 54, 2),
            (16, 90, 1),
            (7, 120, 0),
            (24, 123, 1),
            (40, 120, 2),
            (10, 141, 0),
            (9, 181, 1),
        ] {
            let start = (y * 640 + x) * 4;
            let rgb = &pixels[start..start + 3];
            assert!(
                rgb[channel] > 180 && rgb[(channel + 1) % 3] < 80 && rgb[(channel + 2) % 3] < 80,
                "{x},{y}: {rgb:?}"
            );
        }
        // The Lottie rectangle moves horizontally. Check motion inside its own row,
        // independently of image decode, text updates and other animation deadlines.
        let left = |pixels: &[u8]| {
            (0usize..36)
                .find(|x| pixels[(160 * 640 + x) * 4] > 180)
                .expect("Lottie red rectangle")
        };
        let start = left(&pixels);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let wake = renderer
                .ui_deadline()
                .expect("playing Lottie should request a frame");
            assert!(Instant::now() < deadline, "static Lottie at {start}");
            std::thread::sleep(wake.saturating_duration_since(Instant::now()));
            if left(&renderer.render_rgba(&frame).unwrap()).abs_diff(start) >= 2 {
                break;
            }
        }
        renderer.set_ui_reduced_motion(true);
        renderer.render_rgba(&frame).unwrap();
        assert!(renderer.ui_deadline().is_none());
        renderer.set_ui_reduced_motion(false);
        renderer.render_rgba(&frame).unwrap();
        assert!(renderer.ui_deadline().is_some());
        let guard = cfg.shell_handlers.callback_guard();
        renderer.ui_pointer(UiPointer::Down { x: 16., y: 16. });
        renderer.ui_pointer(UiPointer::Up { x: 16., y: 16. });
        for down in [true, false] {
            renderer.ui_pointer(UiPointer::Middle {
                x: 15.,
                y: 195.,
                down,
            });
        }
        drop(guard);
        assert!(matches!(
            cfg.shell_handlers.take_pending_actions().as_slice(),
            [
                crate::config::Action::SpawnTab,
                crate::config::Action::CopyTo
            ]
        ));
    }

    #[test]
    fn sidebar_on_hover_runs_and_marks_the_sidebar_dirty() {
        let source = r#"
import { action, config, run } from "laztty";
let hovered = 0;
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="hover" w="full" h={30} onHover={() => { hovered += 1; run(action.newTab()); }}>
          <text>{String(hovered)}</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, shared, mut renderer, frame) = render_sidebar_renderer(source, demo_view());
        assert_eq!(shared.borrow().renders, 1);
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Move { x, y }).consumed);
        drop(guard);
        let actions = cfg.shell_handlers.take_pending_actions();
        assert!(matches!(
            actions.as_slice(),
            [crate::config::Action::SpawnTab]
        ));
        assert!(renderer.update_ui(|_, _| true));
        let _ = renderer.render_rgba(&frame).unwrap();
        assert!(shared.borrow().renders > 1);
    }

    #[test]
    fn sidebar_press_before_first_render_keeps_its_action() {
        let source = r#"
import { action, config } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="press" w="full" h={30} onPress={() => action.newTab()}>
          <text>press</text>
        </row>
      </col>
    ),
  },
});
"#;
        let cfg =
            crate::config::evaluate(Path::new("/tmp/unrendered-sidebar.tsx"), source).unwrap();
        let shared = Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: None,
        }));
        cfg.shell_handlers.set_view(demo_view());
        let mut renderer =
            laztty_render::Renderer::new_offscreen(640, 480, 144, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(24);
        let width = renderer.sidebar_width_for(640);
        renderer.set_ui(Some(SidebarHost::ui_state(Rc::clone(&shared))));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, width, 480],
            scale: 1.5,
        }));
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let actions = cfg.shell_handlers.take_pending_actions();
        assert!(
            matches!(actions.as_slice(), [crate::config::Action::SpawnTab]),
            "press before the first render must still run its action: {}",
            actions.len()
        );
    }

    #[test]
    fn sidebar_async_handlers_settle_immediately_resolved_promises() {
        let source = r#"
import { action, config, run } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="press" w="full" h={30} onPress={async () => {
          await Promise.resolve();
          run(action.newTab());
        }}>
          <text>press</text>
        </row>
        <row key="hover" w="full" h={30} onHover={async () => {
          await Promise.resolve();
          run(action.search());
        }}>
          <text>hover</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, shared, mut renderer, _frame) = render_sidebar_renderer(source, demo_view());
        let x = 20.0 * 1.5;
        let press_y = 20.0 * 1.5;
        let before_calls = cfg.shell_handlers.vm_calls();
        let before_renders = shared.borrow().renders;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(
            renderer
                .ui_pointer(UiPointer::Down { x, y: press_y })
                .consumed
        );
        assert!(
            renderer
                .ui_pointer(UiPointer::Up { x, y: press_y })
                .consumed
        );
        drop(guard);
        let outcome = poll_ui_callback(
            &cfg.shell_handlers,
            before_calls,
            before_renders,
            cfg.shell_handlers.vm_calls(),
            shared.borrow().renders,
        )
        .expect("press JS callback ran");
        assert!(
            matches!(
                outcome.actions.as_slice(),
                [crate::config::Action::SpawnTab]
            ),
            "immediate async press continuation must settle in place: {}",
            outcome.actions.len()
        );
        let hover_y = 50.0 * 1.5;
        let before_calls = cfg.shell_handlers.vm_calls();
        let before_renders = shared.borrow().renders;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(
            renderer
                .ui_pointer(UiPointer::Move { x, y: hover_y })
                .consumed
        );
        drop(guard);
        let outcome = poll_ui_callback(
            &cfg.shell_handlers,
            before_calls,
            before_renders,
            cfg.shell_handlers.vm_calls(),
            shared.borrow().renders,
        )
        .expect("hover JS callback ran");
        assert!(
            matches!(outcome.actions.as_slice(), [crate::config::Action::Search]),
            "immediate async hover continuation must settle in place: {}",
            outcome.actions.len()
        );
    }

    #[test]
    fn sidebar_async_on_press_action_runs_when_polled() {
        let source = r#"
import { action, config, run } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="async" w="full" h={30} onPress={async () => {
          await Promise.resolve();
          run(action.newTab());
        }}>
          <text>async</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, _shared, mut renderer, _frame) = render_sidebar_renderer(source, demo_view());
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut actions = Vec::new();
        while actions.is_empty() && Instant::now() < deadline {
            actions.extend(cfg.shell_handlers.poll(Instant::now()).actions);
            if actions.is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(matches!(
            actions.as_slice(),
            [crate::config::Action::SpawnTab]
        ));
    }

    #[test]
    fn sidebar_fatal_callback_requests_a_rebuild_without_counting_render_failures() {
        let source = r#"
import { config } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="slow" w="full" h={30} onPress={() => { while (true) {} }}>
          <text>slow</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, shared, mut renderer, _frame) = render_sidebar_renderer(source, demo_view());
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        assert!(cfg.shell_handlers.take_ui_fatal());
        assert_eq!(shared.borrow().failures, 0);
    }

    #[test]
    fn sidebar_pointer_rebuilds_before_arming_the_callback_guard() {
        let source = r#"
import { action, config, tabs } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="press" w="full" h={30} onPress={() => {
          if (tabs.list()[0].title === "fatal") { while (true) {} }
          return action.newTab();
        }}>
          <text>press</text>
        </row>
      </col>
    ),
  },
});
"#;
        let mut fatal_view = demo_view();
        fatal_view.tabs[0].title = "fatal".into();
        let (cfg, shared, mut renderer, frame) = render_sidebar_renderer(source, fatal_view);
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        assert!(cfg.shell_handlers.take_ui_fatal());
        assert_eq!(shared.borrow().failures, 0);
        cfg.shell_handlers.set_view(demo_view());
        renderer.update_ui(|_, _| true);
        cfg.shell_handlers.rebuild().unwrap();
        let _ = renderer.render_rgba(&frame).unwrap();
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let actions = cfg.shell_handlers.take_pending_actions();
        assert!(
            matches!(actions.as_slice(), [crate::config::Action::SpawnTab]),
            "pointer callback after a rebuild must run against the new state: {}",
            actions.len()
        );
    }

    #[test]
    fn fatal_ui_callback_skips_poll_for_pending_continuations() {
        let source = r#"
import { config } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="slow" w="full" h={30} onPress={() => { while (true) {} }}>
          <text>slow</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, shared, mut renderer, _frame) = render_sidebar_renderer(source, demo_view());
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let before_calls = cfg.shell_handlers.vm_calls();
        let before_renders = shared.borrow().renders;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let fatal = cfg.shell_handlers.take_ui_fatal();
        assert!(fatal);
        let outcome = poll_ui_continuation(
            &cfg.shell_handlers,
            before_calls,
            before_renders,
            cfg.shell_handlers.vm_calls(),
            shared.borrow().renders,
            fatal,
        );
        assert!(
            outcome.is_none(),
            "a fatal UI callback must not poll pending continuations"
        );
    }

    #[test]
    fn sidebar_callback_errors_are_reported_without_counting_render_failures() {
        let source = r#"
import { config } from "laztty";
config({
  script: { timeLimit: 1000 },
  sidebar: {
    width: 24,
    render: () => (
      <col w="full" h="full" pad={8}>
        <row key="throws" w="full" h={30} onPress={() => { throw new Error("boom"); }}>
          <text>throws</text>
        </row>
      </col>
    ),
  },
});
"#;
        let (cfg, shared, mut renderer, _frame) = render_sidebar_renderer(source, demo_view());
        let x = 20.0 * 1.5;
        let y = 20.0 * 1.5;
        let guard = cfg.shell_handlers.callback_guard();
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        drop(guard);
        let errors = cfg.shell_handlers.take_callback_errors();
        assert!(
            errors.iter().any(|error| error.contains("boom")),
            "{errors:?}"
        );
        assert_eq!(shared.borrow().failures, 0);
    }
}
