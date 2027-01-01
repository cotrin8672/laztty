use super::{AttachedWindow, Wake, dpi, hwnd};
use crate::{
    gui::{apply_render_options, scaled_font_size, set_acrylic},
    keyboard::ShortcutState,
    options::{Background, Options},
    session_wire::{Command, Reload},
    watch::PathWatcher,
};
use anyhow::{Result, ensure};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use winit::event_loop::EventLoopProxy;

#[derive(Default)]
pub(super) struct Config {
    watcher: Option<PathWatcher>,
    pub deadline: Option<Instant>,
    pub error: Option<String>,
}

impl Config {
    pub fn watch(options: &Options, proxy: &EventLoopProxy<Wake>) -> Self {
        if options.config_path.is_none() {
            return Self::default();
        }
        let notify = proxy.clone();
        let paths = options.config_watch_paths();
        let mut config = Self::with_watcher(PathWatcher::files(paths, move || {
            let _ = notify.send_event(Wake::ConfigChanged);
        }));
        config.error = options.config_error.clone();
        config
    }

    fn with_watcher(watcher: Result<PathWatcher>) -> Self {
        let watcher = watcher
            .map_err(|error| {
                tracing::warn!("Configuration watch unavailable, reload manually: {error:#}");
            })
            .ok();
        let mut config = Self {
            watcher,
            ..Self::default()
        };
        // Cover changes between reading the file and registering its parent.
        config.arm();
        config
    }

    pub fn arm(&mut self) {
        self.deadline = Some(Instant::now() + Duration::from_millis(150));
    }

    fn set_failed_watch_paths(&mut self, watch_paths: Vec<PathBuf>) {
        if watch_paths.is_empty() {
            return;
        }
        let result = match &mut self.watcher {
            Some(watcher) => watcher.set_paths(watch_paths),
            None => return,
        };
        match result {
            Ok(true) => self.arm(),
            Ok(false) => {}
            Err(error) => tracing::warn!("{error:#}"),
        }
    }

    fn read(&self, current: &Options, force: bool) -> (Result<Option<Options>>, Vec<PathBuf>) {
        if !force
            && (self.error.is_none() || self.error == current.config_error)
            && current.config_is_unchanged()
        {
            return (Ok(None), Vec::new());
        }
        let (result, watch_paths) = current.reload_observed();
        let result = result.map(Some).and_then(|new| {
            ensure!(
                current.config_text.is_none()
                    || new.as_ref().is_some_and(|new| new.config_text.is_some()),
                "configuration file disappeared"
            );
            Ok(new)
        });
        (result, watch_paths)
    }
}

fn reload_force(force: bool, sidebar_disabled: bool) -> bool {
    force || sidebar_disabled
}

impl AttachedWindow {
    pub(super) fn reload(&mut self, force: bool) {
        if self.options.config_path.is_none() {
            return;
        }
        if let Some(watcher) = &mut self.config.watcher
            && let Err(error) = watcher.refresh()
        {
            tracing::warn!("{error:#}");
        }
        let sidebar_disabled = self.sidebar_shared.borrow().disabled;
        let result = self.apply_config(reload_force(force, sidebar_disabled));
        if result.is_ok()
            && let Some(watcher) = &mut self.config.watcher
        {
            let paths = self.options.config_watch_paths();
            match watcher.set_paths(paths) {
                Ok(_) => {
                    if !self.options.config_is_unchanged() {
                        self.config.arm();
                    }
                }
                Err(error) => tracing::warn!("{error:#}"),
            }
        }
        self.config.error = match result {
            Ok(()) => self.options.config_error.clone(),
            Err(error) => {
                tracing::warn!("{error:#}");
                Some(format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " "))
            }
        };
        self.window.request_redraw();
    }

    fn apply_config(&mut self, force: bool) -> Result<()> {
        let (read, watch_paths) = self.config.read(&self.options, force);
        if read.is_err() {
            self.config.set_failed_watch_paths(watch_paths);
        }
        let Some(mut new) = read? else {
            return Ok(());
        };
        let hwnd = hwnd(&self.window)?;
        let previous = self.options.background;
        new.apply_backdrop(previous, |enable| set_acrylic(hwnd, enable))?;
        let old_acrylic = previous == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        let dpi = dpi(&self.window);
        let (zoom, font_size) = scaled_font_size(new.font_size, self.zoom, new.font_zoom_factor);
        if let Err(error) =
            self.visual
                .renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        let palette_changed = new.palette.foreground != self.options.palette.foreground
            || new.palette.background != self.options.palette.background
            || new.palette.ansi != self.options.palette.ansi
            || new.palette.generate_extended != self.options.palette.generate_extended;
        if let Err(error) = self.apply_session_config(&new, palette_changed) {
            if old_acrylic != acrylic {
                let _ = set_acrylic(hwnd, old_acrylic);
            }
            let (_, old_size) = scaled_font_size(
                self.options.font_size,
                self.zoom,
                self.options.font_zoom_factor,
            );
            self.visual.renderer.reconfigure(
                dpi,
                self.options.opacity,
                self.options.font.as_deref(),
                old_size,
            )?;
            return Err(error);
        }
        if self.options.resize_only != new.resize_only {
            self.window.set_decorations(!new.resize_only);
        }
        apply_render_options(&mut self.visual.renderer, &new);
        new.shell_handlers
            .set_waker(Some(Self::script_waker(&self.output_proxy)));
        new.shell_handlers.set_view(self.script_view.clone());
        self.zoom = zoom;
        if palette_changed && let Some(scene) = &mut self.scene {
            scene.clear_waiting();
        }
        self.options.shell_handlers.close_exec();
        self.options = new;
        if !crate::window_state::apply_setting_change(
            &mut self.animations_enabled,
            self.options.disable_motion,
            &mut self.split_transition,
            &mut self.visual.renderer,
        ) {
            self.settle_wheel();
        }
        self.sync_sidebar_config(true);
        self.poll_script(Instant::now());
        self.cursor_color = None;
        self.shell_events.clear();
        self.modal.close_palette();
        *self.shortcut.borrow_mut() = ShortcutState::new(self.options.keys.clone());
        self.update_surface_shortcuts();
        self.displayed_layout = None;
        self.resize()
    }

    /// Follow a system light/dark switch when the theme is a light/dark pair.
    /// The other window settings stay as they are.
    pub(super) fn set_appearance(&mut self, appearance: crate::config::Appearance) -> Result<()> {
        if self.options.appearance == appearance {
            return Ok(());
        }
        self.options.appearance = appearance;
        if !self.options.theme.follows_appearance() {
            return Ok(());
        }
        self.options.palette = self.options.theme.theme(appearance).palette();
        if let Err(error) = self.apply_session_config(&self.options, true)
            && !(self.link.is_some() && self.client.closed())
        {
            return Err(error);
        }
        crate::gui::apply_render_palette(&mut self.visual.renderer, &self.options);
        if let Some(scene) = &mut self.scene {
            scene.clear_waiting();
        }
        self.cursor_color = None;
        self.displayed_layout = None;
        self.window.request_redraw();
        Ok(())
    }

    fn apply_session_config(&self, new: &Options, palette_changed: bool) -> Result<()> {
        let settings = Reload {
            default_command: new.default_command.clone(),
            style: new.launch_style(),
            palette_changed,
            filter: crate::session_wire::ShellEventFilter {
                desktop_notifications: true,
                ..new.shell_handlers.filter()
            },
            color: new.color_output,
            kitty_graphics: new.kitty_graphics,
            terminal_settings: new.terminal_settings.clone(),
            shell_env: new.shell_env.clone(),
        };
        settings.validate()?;
        self.client.send(Command::Reload(Box::new(settings)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_sidebar_forces_reload_even_when_config_is_unchanged() {
        assert!(!reload_force(false, false));
        assert!(reload_force(false, true));
        assert!(reload_force(true, false));
    }

    #[test]
    fn legacy_lua_notice_does_not_force_an_unchanged_reload() {
        let directory = tempfile::tempdir().unwrap();
        let canonical = directory.path().join("laztty.ts");
        std::fs::write(
            directory.path().join("laztty.lua"),
            "return { font_size = 99 }",
        )
        .unwrap();
        let options = Options::load_with_default_path(std::iter::empty(), Some(canonical))
            .unwrap()
            .unwrap();
        assert!(options.config_error.is_some());
        let config = Config {
            watcher: None,
            deadline: None,
            error: options.config_error.clone(),
        };
        assert!(config.read(&options, false).0.unwrap().is_none());
    }

    #[test]
    fn failed_read_returns_watch_targets_for_missing_imports() {
        let directory = tempfile::tempdir().unwrap();
        let entry = directory.path().join("laztty.ts");
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nconfig({ font: { size: 14 } });",
        )
        .unwrap();
        let options = Options::load_with_default_path(std::iter::empty(), Some(entry.clone()))
            .unwrap()
            .unwrap();
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nimport { size } from \"./parts/colors\";\nconfig({ font: { size } });",
        )
        .unwrap();
        let config = Config::default();
        let (result, watch) = config.read(&options, false);
        assert!(result.is_err());
        let candidate =
            std::path::absolute(directory.path().join("parts").join("colors.ts")).unwrap();
        assert!(watch.contains(&candidate), "{watch:?}");
    }

    #[test]
    fn failed_directory_watch_keeps_the_window_and_initial_reload() {
        let config = Config::with_watcher(Err(anyhow::anyhow!("directory unavailable")));
        assert!(config.watcher.is_none());
        assert!(config.deadline.is_some());
        assert!(config.error.is_none());

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("laztty.ts");
        std::fs::write(
            &path,
            "import { config } from \"laztty\";\nconfig({ font: { size: 17 } });",
        )
        .unwrap();
        let options =
            Options::parse(["--config-file".into(), path.to_str().unwrap().into()].into_iter())
                .unwrap()
                .unwrap();
        assert!(config.read(&options, false).0.unwrap().is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(config.read(&options, false).0.is_err());
        assert_eq!(options.font_size, 17.);
        std::fs::write(
            &path,
            "import { config } from \"laztty\";\nconfig({ font: { size: 18 } });",
        )
        .unwrap();
        assert_eq!(
            config.read(&options, true).0.unwrap().unwrap().font_size,
            18.
        );
    }

    #[test]
    fn failed_read_arms_after_broadening_watch_targets() {
        let directory = tempfile::tempdir().unwrap();
        let entry = directory.path().join("laztty.ts");
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nconfig({ font: { size: 14 } });",
        )
        .unwrap();
        let options = Options::load_with_default_path(std::iter::empty(), Some(entry.clone()))
            .unwrap()
            .unwrap();
        let watcher = PathWatcher::files([entry.clone()], || {}).unwrap();
        let mut config = Config {
            watcher: Some(watcher),
            deadline: None,
            error: None,
        };
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nimport { size } from \"./parts/colors\";\nconfig({ font: { size } });",
        )
        .unwrap();
        let (result, watch) = config.read(&options, false);
        assert!(result.is_err());
        config.set_failed_watch_paths(watch);
        assert!(config.deadline.is_some());
    }

    #[test]
    fn repeated_failed_reads_do_not_rearm_unchanged_watch_paths() {
        let directory = tempfile::tempdir().unwrap();
        let entry = directory.path().join("laztty.ts");
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nconfig({ font: { size: 14 } });",
        )
        .unwrap();
        let options = Options::load_with_default_path(std::iter::empty(), Some(entry.clone()))
            .unwrap()
            .unwrap();
        let watcher = PathWatcher::files([entry.clone()], || {}).unwrap();
        let mut config = Config {
            watcher: Some(watcher),
            deadline: None,
            error: None,
        };
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nimport { size } from \"./parts/colors\";\nconfig({ font: { size } });",
        )
        .unwrap();
        let (result, watch) = config.read(&options, false);
        assert!(result.is_err());
        config.set_failed_watch_paths(watch);
        assert!(config.deadline.is_some());
        config.deadline = None;
        let (result, watch) = config.read(&options, false);
        assert!(result.is_err());
        config.set_failed_watch_paths(watch);
        assert!(config.deadline.is_none());
    }

    #[test]
    fn failed_read_without_a_watcher_does_not_arm() {
        let mut config = Config::default();
        config.set_failed_watch_paths(vec![PathBuf::from("laztty.ts")]);
        assert!(config.deadline.is_none());
    }

    #[test]
    fn read_reloads_when_an_imported_file_changes() {
        let directory = tempfile::tempdir().unwrap();
        let entry = directory.path().join("laztty.ts");
        let colors = directory.path().join("colors.ts");
        std::fs::write(&colors, "export const size = 14;").unwrap();
        std::fs::write(
            &entry,
            "import { config } from \"laztty\";\nimport { size } from \"./colors\";\nconfig({ font: { size } });",
        )
        .unwrap();
        let options =
            Options::parse(["--config-file".into(), entry.to_str().unwrap().into()].into_iter())
                .unwrap()
                .unwrap();
        let config = Config::default();
        assert!(config.read(&options, false).0.unwrap().is_none());
        std::fs::write(&colors, "export const size = 19;").unwrap();
        let changed = config.read(&options, false).0.unwrap().unwrap();
        assert_eq!(changed.font_size, 19.);
        assert!(config.read(&changed, false).0.unwrap().is_none());
    }
}
