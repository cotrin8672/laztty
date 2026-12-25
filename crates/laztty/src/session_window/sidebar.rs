use super::AttachedWindow;
use crate::config::ShellHandlers;
use laztty_render::{
    Color, TextStyle, UiPlacement, UiPointer, UiPointerResult, UiState, col, text,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use windows_sys::Win32::Foundation::POINT;

pub(super) struct SidebarShared {
    pub handlers: ShellHandlers,
    pub failures: u8,
    pub disabled: bool,
    pub error: Option<String>,
    pub renders: u64,
    pub config_path: Option<PathBuf>,
    pub retry: bool,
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
    host.shared.borrow_mut().renders += 1;
    let outcome = handlers.render_sidebar();
    if let Some(message) = outcome.error {
        let mut shared = host.shared.borrow_mut();
        if outcome.fatal {
            shared.failures = shared.failures.saturating_add(1);
            if shared.failures >= 3 {
                shared.disabled = true;
            } else {
                shared.retry = true;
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
    }
    outcome.el.unwrap_or_else(laztty_render::col)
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
                shared.retry = false;
            }
        }
        self.sidebar_active = self.options.sidebar_width.is_some()
            && self.options.shell_handlers.sidebar_render().is_some();
        if self.sidebar_active {
            let state = SidebarHost::ui_state(Rc::clone(&self.sidebar_shared));
            self.visual.renderer.set_ui(Some(state));
        } else {
            self.visual.renderer.set_ui(None);
            self.visual.renderer.place_ui(None);
        }
    }

    pub(super) fn mark_sidebar_dirty(&mut self) {
        if self.sidebar_active {
            self.visual.renderer.update_ui(|_, _| true);
        }
        self.window.request_redraw();
    }

    pub(super) fn place_sidebar_ui(&mut self) {
        if !self.sidebar_active {
            self.visual.renderer.place_ui(None);
            return;
        }
        let width = self.visual.renderer.sidebar_width_for(self.size.0);
        if width == 0 || self.size.1 == 0 {
            self.visual.renderer.place_ui(None);
            return;
        }
        let scale = self.size.2 as f32 / 96.0;
        self.visual.renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, width, self.size.1],
            scale,
        }));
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
        let before_calls = self.options.shell_handlers.vm_calls();
        let before_renders = self.sidebar_shared.borrow().renders;
        let result = self.visual.renderer.ui_pointer(event);
        if result.consumed {
            self.run_script_pending(None);
            let after_calls = self.options.shell_handlers.vm_calls();
            let after_renders = self.sidebar_shared.borrow().renders;
            let rendered = after_renders.saturating_sub(before_renders);
            if after_calls > before_calls.saturating_add(rendered) {
                self.mark_sidebar_dirty();
            }
            self.window.request_redraw();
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
            retry: false,
        }))
    }

    #[test]
    fn repeated_fatal_sidebar_failures_disable_rendering_until_reload() {
        let shared = shared(
            "import { config } from \"laztty\";\nconfig({ sidebar: { render: () => { while (true) {} } } });",
        );
        let state = SidebarHost::ui_state(Rc::clone(&shared));
        for _ in 0..3 {
            let _ = render_sidebar(&state);
            assert!(shared.borrow().retry || shared.borrow().disabled);
        }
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
            next_image_frame: None,
        }
    }

    fn save_png(
        renderer: &mut laztty_render::Renderer,
        frame: &laztty_terminal_api::Frame,
        name: &str,
    ) {
        let Some(directory) = std::env::var_os("LAZTTY_SIDEBAR_PNG_DIR") else {
            return;
        };
        let pixels = renderer.render_rgba(frame).unwrap();
        let (width, height) = (960_u32, 600_u32);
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

    fn render_sidebar_png(source: &str, file: &str) {
        let cfg = crate::config::evaluate(Path::new("/tmp/sidebar-preview.tsx"), source).unwrap();
        let shared = Rc::new(RefCell::new(SidebarShared {
            handlers: cfg.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: None,
            retry: false,
        }));
        cfg.shell_handlers.set_view(demo_view());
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
            save_png(&mut renderer, &frame, file);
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
config({ sidebar: { width: 24, render: DefaultSidebar } });
"#,
            "default-sidebar.png",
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

config({ sidebar: { width: 24, render: Sidebar } });
"##,
            "usage-meter.png",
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
            retry: false,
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
        assert!(renderer.ui_pointer(UiPointer::Down { x, y }).consumed);
        assert!(renderer.ui_pointer(UiPointer::Up { x, y }).consumed);
        let actions = cfg.shell_handlers.take_pending_actions();
        assert!(matches!(
            actions.as_slice(),
            [crate::config::Action::SpawnTab]
        ));
    }
}
