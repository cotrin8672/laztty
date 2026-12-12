use super::{Host, win32::set_acrylic};
use crate::{gui::window_dpi, keyboard::ShortcutState, options::Background};
use anyhow::Result;
use std::time::Instant;

impl Host {
    pub(super) fn reload(&mut self, force: bool) {
        if let Some(watcher) = &mut self.config_watcher
            && let Err(error) = watcher.refresh()
        {
            tracing::warn!("{error:#}");
        }
        if self.options.config_path.is_none() {
            return;
        }
        let source = match self.options.read_config_source() {
            Ok(source) => Some(source),
            Err(error) => {
                if !force {
                    tracing::warn!("{error:#}");
                    self.config_error = Some(
                        format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " "),
                    );
                    self.invalidate();
                    return;
                }
                None
            }
        };
        if !force
            && self.config_error.is_none()
            && let Some(source) = &source
            && self.options.config_text == *source
        {
            return;
        }
        let result = self.apply_config(force, source);
        if result.is_ok()
            && let Some(watcher) = &mut self.config_watcher
        {
            if let Err(error) = watcher.refresh() {
                tracing::warn!("{error:#}");
            } else if !self.options.config_is_unchanged() {
                self.timers.arm_config(Instant::now());
            }
        }
        self.config_error = result.err().map(|error| {
            tracing::warn!("{error:#}");
            format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " ")
        });
        self.invalidate();
    }

    fn apply_config(&mut self, force: bool, preloaded: Option<Option<String>>) -> Result<()> {
        let mut new = match preloaded {
            Some(text) => self.options.reload_with_source(text)?,
            None => self.options.reload()?,
        };
        if self.options.config_text.is_some() && new.config_text.is_none() {
            anyhow::bail!("configuration file disappeared");
        }
        let previous = self.backdrop().0;
        new.apply_backdrop(previous, |enable| set_acrylic(self.hwnd, enable))?;
        let old_acrylic = previous == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        let dpi = window_dpi(&self.window);
        let (zoom_steps, font_size) =
            scaled_font_size(new.font_size, self.zoom_steps, new.font_zoom_factor);
        if let Err(error) =
            self.renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(self.hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        if self.options.resize_only != new.resize_only {
            self.window.set_decorations(!new.resize_only);
        }
        self.renderer.set_pane_cards(acrylic);
        self.renderer
            .set_sidebar_columns(new.status_line.tab_max_width.get());
        self.resize(true)?;
        self.renderer
            .set_pane_focus_glow(new.palette.pane_focus_glow());
        let style = new.launch_style();
        if new.palette.foreground != self.options.palette.foreground
            || new.palette.background != self.options.palette.background
            || new.palette.ansi != self.options.palette.ansi
        {
            self.session
                .for_each(|session| style.apply_palette(session));
        }
        self.session.for_each(|session| style.apply_cursor(session));
        self.zoom_steps = zoom_steps;
        self.backdrop_override = None;
        self.renderer.set_synthetic_bold(new.synthetic_bold);
        let webview_changed = self.options.webview != new.webview;
        self.options = new;
        self.notifications
            .shell_notifications
            .update(&self.options.shell_handlers);
        self.shell_event_error = None;
        self.cursor_color = None;
        *self.shortcuts.borrow_mut() = ShortcutState::new(self.options.keys.clone());
        self.refresh_webview_shortcuts();
        if webview_changed {
            self.configure_webview();
        } else if force {
            self.reload_webview();
        }
        Ok(())
    }

    pub(super) fn backdrop(&self) -> (Background, f32) {
        self.backdrop_override
            .unwrap_or((self.options.background, self.options.opacity))
    }

    pub(super) fn zoom_by(&mut self, delta: Option<i32>) -> Result<()> {
        let dpi = window_dpi(&self.window);
        let opacity = self.backdrop().1;
        if crate::gui::zoom_font(
            &mut self.renderer,
            &self.options,
            &mut self.zoom_steps,
            delta,
            dpi,
            opacity,
        )? {
            self.resize(true)?;
        }
        Ok(())
    }

    pub(super) fn toggle_backdrop(&mut self) -> Result<()> {
        let current = self.backdrop().0;
        self.backdrop_override = Some(crate::gui::toggle_backdrop(
            &mut self.renderer,
            &self.options,
            self.hwnd,
            current,
        )?);
        self.invalidate();
        Ok(())
    }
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

#[cfg(test)]
#[test]
fn configured_font_zoom_keeps_the_base_size_and_limits() {
    assert_eq!(scaled_font_size(10., 0, 1.25), (0, 10.));
    assert_eq!(scaled_font_size(10., 1, 1.25), (1, 12.5));
    assert_eq!(scaled_font_size(10., -1, 1.25), (-1, 8.));
    assert_eq!(scaled_font_size(10., i32::MAX, 1.01).1, 256.);
    assert_eq!(scaled_font_size(10., i32::MIN, 1.01).1, 1.);
}
