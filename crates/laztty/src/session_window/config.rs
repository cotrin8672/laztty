use super::{AttachedWindow, Wake, dpi, hwnd};
use crate::{
    gui::{scaled_font_size, set_acrylic},
    keyboard::ShortcutState,
    options::{Background, Options},
    session_wire::{Command, Reload},
    watch::PathWatcher,
};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};
use winit::event_loop::EventLoopProxy;

#[derive(Default)]
pub(super) struct Config {
    watcher: Option<PathWatcher>,
    pub deadline: Option<Instant>,
    pub error: Option<String>,
}

impl Config {
    pub fn watch(options: &Options, proxy: &EventLoopProxy<Wake>) -> Self {
        let Some(path) = &options.config_path else {
            return Self::default();
        };
        let notify = proxy.clone();
        Self::with_watcher(PathWatcher::file(path, move || {
            let _ = notify.send_event(Wake::ConfigChanged);
        }))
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

    fn read(&self, current: &Options, force: bool) -> Result<Option<Options>> {
        let new = if force {
            current.reload()?
        } else {
            let text = current.read_config_source()?;
            if self.error.is_none() && current.config_text == text {
                return Ok(None);
            }
            current.reload_with_source(text)?
        };
        ensure!(
            current.config_text.is_none() || new.config_text.is_some(),
            "configuration file disappeared"
        );
        Ok(Some(new))
    }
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
        let result = self.apply_config(force);
        if result.is_ok()
            && let Some(watcher) = &mut self.config.watcher
        {
            if let Err(error) = watcher.refresh() {
                tracing::warn!("{error:#}");
            } else if !self.options.config_is_unchanged() {
                self.config.arm();
            }
        }
        self.config.error = result.err().map(|error| {
            tracing::warn!("{error:#}");
            format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " ")
        });
        self.window.request_redraw();
    }

    fn apply_config(&mut self, force: bool) -> Result<()> {
        let Some(mut new) = self.config.read(&self.options, force)? else {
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
            self.renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        let palette_changed = new.palette.foreground != self.options.palette.foreground
            || new.palette.background != self.options.palette.background
            || new.palette.ansi != self.options.palette.ansi;
        if self.client.local.is_some()
            && let Err(error) = self.apply_session_config(&new, palette_changed)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(hwnd, old_acrylic);
            }
            let (_, old_size) = scaled_font_size(
                self.options.font_size,
                self.zoom,
                self.options.font_zoom_factor,
            );
            self.renderer.reconfigure(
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
        self.renderer.set_pane_cards(acrylic);
        self.renderer
            .set_sidebar_columns(new.status_line.tab_max_width.get());
        self.renderer
            .set_pane_focus_glow(new.palette.pane_focus_glow());
        self.renderer.set_synthetic_bold(new.synthetic_bold);
        self.zoom = zoom;
        let webview_changed = self.options.webview != new.webview;
        if palette_changed && let Some(scene) = &mut self.scene {
            scene.clear_waiting();
        }
        self.options = new;
        self.cursor_color = None;
        self.shell_events.clear();
        self.palette = None;
        *self.shortcut.borrow_mut() = ShortcutState::new(self.options.keys.clone());
        self.reload_webview_config(webview_changed, force);
        self.displayed_layout = None;
        self.resize()
    }

    fn apply_session_config(&self, new: &Options, palette_changed: bool) -> Result<()> {
        let settings = Reload {
            default_command: new.default_command.clone(),
            style: new.launch_style(),
            palette_changed,
            filter: new.shell_handlers.filter(),
            color: new.color_output,
            kitty_graphics: new.kitty_graphics,
        };
        settings.validate()?;
        self.client.send(Command::Reload(Box::new(settings)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_directory_watch_keeps_the_window_and_initial_reload() {
        let config = Config::with_watcher(Err(anyhow::anyhow!("directory unavailable")));
        assert!(config.watcher.is_none());
        assert!(config.deadline.is_some());
        assert!(config.error.is_none());

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("laztty.lua");
        std::fs::write(&path, "return { font_size=17 }").unwrap();
        let options =
            Options::parse(["--config-file".into(), path.to_str().unwrap().into()].into_iter())
                .unwrap()
                .unwrap();
        assert!(config.read(&options, false).unwrap().is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(config.read(&options, false).is_err());
        assert_eq!(options.font_size, 17.);
        std::fs::write(&path, "return { font_size=18 }").unwrap();
        assert_eq!(config.read(&options, true).unwrap().unwrap().font_size, 18.);
    }
}
