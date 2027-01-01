use super::AttachedWindow;
use crate::config::{Action, ScriptView};
use std::{sync::Arc, time::Instant};
use winit::event_loop::EventLoopProxy;

impl AttachedWindow {
    pub(super) fn script_waker(
        proxy: &EventLoopProxy<crate::gui::Wake>,
    ) -> Arc<dyn Fn() + Send + Sync> {
        let proxy = proxy.clone();
        Arc::new(move || {
            let _ = proxy.send_event(crate::gui::Wake::Script);
        })
    }

    fn script_rows_cols(&self) -> (u16, u16) {
        self.scene.as_ref().map_or_else(
            || {
                let (w, h) = (self.size.0, self.size.1);
                if w == 0 || h == 0 {
                    self.options.initial_grid
                } else {
                    crate::host::grid_for_client(&self.visual.renderer, w, h)
                }
            },
            |scene| scene.grid,
        )
    }

    pub(super) fn sync_script_state(&mut self) {
        if self.remote_paused() {
            return;
        }
        let (cols, rows) = self.script_rows_cols();
        let next = self.scene.as_ref().map_or_else(
            || ScriptView {
                session_name: self.session_name.clone().unwrap_or_default(),
                active_tab: None,
                tabs: Vec::new(),
                active_pane: None,
                focused: self.focused,
                cols,
                rows,
            },
            |scene| scene.script_view(self.session_name.as_deref(), self.focused),
        );
        let state_changed = self.script_view != next;
        let tabs_changed = self.script_view.tabs != next.tabs;
        let focus_changed = self.script_view.focused != next.focused;
        if state_changed {
            self.script_view = next.clone();
            self.options.shell_handlers.set_view(next);
        }
        if tabs_changed {
            let outcome = self.options.shell_handlers.dispatch_tabs_changed();
            if let Some(error) = outcome.error {
                self.show_notice(format!("TypeScript handler for tab changes: {error:#}"));
            }
            self.run_script_actions(outcome.actions, None, "TypeScript handler for tab changes");
            if outcome.async_pending {
                self.poll_script(Instant::now());
            }
        }
        if focus_changed {
            let focused = self.script_view.focused;
            let outcome = self.options.shell_handlers.dispatch_focus_changed(focused);
            if let Some(error) = outcome.error {
                self.show_notice(format!("TypeScript handler for focus changes: {error:#}"));
            }
            self.run_script_actions(
                outcome.actions,
                None,
                "TypeScript handler for focus changes",
            );
            if outcome.async_pending {
                self.poll_script(Instant::now());
            }
        }
        if state_changed {
            self.script_state_changed();
        }
    }

    pub(super) fn run_script_actions(
        &mut self,
        actions: Vec<Action>,
        source_pane: Option<u64>,
        context: &str,
    ) {
        if actions.is_empty() {
            return;
        }
        for action in actions {
            if let Err(error) = self.perform(action, source_pane) {
                self.show_notice(format!("{context}: {error:#}"));
            }
        }
        self.script_state_changed();
    }

    pub(super) fn run_script_pending(&mut self, source_pane: Option<u64>) {
        let actions = self.options.shell_handlers.take_pending_actions();
        if !actions.is_empty() {
            self.run_script_actions(actions, source_pane, "TypeScript action");
        }
    }

    pub(super) fn poll_script(&mut self, now: Instant) {
        let outcome = self.options.shell_handlers.poll(now);
        self.apply_script_poll(outcome);
    }

    pub(super) fn apply_script_poll(&mut self, outcome: crate::config::PollOutcome) {
        if let Some(error) = outcome.error {
            self.show_notice(format!("TypeScript: {error:#}"));
        }
        let errors = self.options.shell_handlers.take_callback_errors();
        for error in errors {
            self.show_notice(format!("TypeScript callback: {error}"));
        }
        if self.options.shell_handlers.take_ui_fatal() {
            self.show_notice("TypeScript callback stopped by the time or memory limit");
        }
        if !outcome.actions.is_empty() {
            self.run_script_actions(outcome.actions, outcome.source_pane, "TypeScript action");
        }
        if outcome.entered {
            self.script_state_changed();
        }
    }

    pub(super) fn script_state_changed(&mut self) {
        self.mark_sidebar_dirty();
    }
}
