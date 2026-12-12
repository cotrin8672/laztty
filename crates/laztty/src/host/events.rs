use super::{Host, Wake, dropped_files::DropHost, grid_for_client};
use crate::gui::{WindowEvent, window_dpi};
use anyhow::Result;
use laztty_core::Modifiers;
use laztty_session::SshHost;
use std::{sync::atomic::Ordering, time::Instant};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Input::KeyboardAndMouse::GetCapture,
        WindowsAndMessaging::{WM_DISPLAYCHANGE, WM_SETTINGCHANGE},
    },
};
use winit::{event::WindowEvent as WinitEvent, window::CursorIcon};

impl Host {
    /// The revealed title bar around its buttons drags the window.
    pub(super) fn caption_hit(&self, point: POINT) -> bool {
        let blocked = self.pointer.blocks_chrome();
        crate::window_state::chrome_caption_hit(&self.window, &self.chrome, blocked, point)
    }

    /// The revealed Maximize button, reported to Windows for snap layouts.
    pub(super) fn maximize_hit(&self, point: POINT) -> bool {
        let blocked = self.pointer.blocks_chrome();
        crate::window_state::chrome_maximize_hit(&self.window, &self.chrome, blocked, point)
    }

    fn title_bar_enabled(&self) -> bool {
        crate::window_state::title_bar_enabled(&self.window)
    }

    /// Follow the pointer for the title bar unless a terminal gesture owns it.
    pub(super) fn chrome_pointer(&mut self, point: Option<POINT>) {
        let blocked = self.pointer.blocks_chrome();
        if crate::window_state::chrome_pointer_moved(
            &mut self.chrome,
            point,
            blocked,
            Instant::now(),
        ) {
            self.invalidate();
        }
    }

    pub(super) fn event(&mut self, event: WindowEvent) -> Result<()> {
        // Native move/resize loops can dispatch events without returning to
        // about_to_wait. Service elapsed work on those events as well.
        self.run_due_timers(Instant::now());
        match event {
            WindowEvent::CheckDeadlines | WindowEvent::TaskbarButtonCreated => (),
            WindowEvent::FilesDropped(point, paths) => self.legacy_file_drop(point, paths)?,
            WindowEvent::NonClientMove(point) => self.chrome_pointer(Some(point)),
            WindowEvent::NonClientLeave => self.chrome_pointer(None),
            WindowEvent::MaximizeButton => crate::chrome::press_window_button(
                &self.window,
                self.hwnd,
                crate::chrome::WindowButton::Maximize,
            ),
            WindowEvent::FlushKeyboard => self.flush_keyboard(true)?,
            WindowEvent::Wake(Wake::PointerCancelled) => {
                // ReleaseCapture precedes winit's public button-up event. A new
                // gesture may already have captured again before this wake.
                // SAFETY: `GetCapture` takes no parameters and returns the current capture HWND or null.
                if unsafe { GetCapture() } != self.hwnd {
                    self.webview_capture_lost();
                    self.cancel_pointer();
                }
            }
            WindowEvent::Wake(Wake::Exit)
            | WindowEvent::Winit(WinitEvent::CloseRequested | WinitEvent::Destroyed) => {
                self.exit = true
            }
            WindowEvent::Wake(Wake::Output) => {
                self.notifications.queued.store(false, Ordering::Release);
                self.poll_clipboard();
                self.poll_shell_events();
                if self.exit {
                    return Ok(());
                }
                self.session.drain_inactive();
                self.retire_exited()?;
                if self.exit {
                    return Ok(());
                }
                self.advance_form_anchor(Instant::now());
                self.drain_socket_placements();
                self.update_socket_compositing();
                self.advance_hidden_socket_webview();
                if self.overlay.has_active_search_query() {
                    // Coalesce live history rescans. Output notifications remain
                    // held until the next snapshot, so input stays responsive.
                    self.timers.arm_search(Instant::now());
                } else {
                    self.invalidate();
                }
            }
            WindowEvent::Wake(Wake::ConfigChanged) => {
                self.timers.arm_config(Instant::now());
            }
            WindowEvent::Wake(Wake::WebAssetsChanged) => {
                self.timers.arm_web_assets(Instant::now());
            }
            WindowEvent::Wake(Wake::WebView) => self.poll_webview()?,
            WindowEvent::Wake(Wake::KittyDnd) => self.handle_dnd_events(),
            WindowEvent::Wake(Wake::FormRequest) => self.poll_form_requests(),
            WindowEvent::Wake(Wake::ClosePane) => self.close_active_pane()?,
            WindowEvent::Wake(Wake::CloseTab) => self.close_active_tab()?,
            WindowEvent::Winit(
                event @ (WinitEvent::CursorMoved { .. }
                | WinitEvent::MouseInput { .. }
                | WinitEvent::MouseWheel { .. }
                | WinitEvent::ModifiersChanged(_)
                | WinitEvent::CursorLeft { .. }),
            ) => self.pointer_event(event)?,
            WindowEvent::Winit(WinitEvent::RedrawRequested) => {
                if std::mem::take(&mut self.taskbar_order_pending) {
                    self.sync_taskbar_order();
                }
                self.retire_exited()?;
                if !self.exit {
                    self.paint()?;
                }
            }
            WindowEvent::Winit(WinitEvent::Resized(_) | WinitEvent::ScaleFactorChanged { .. }) => {
                self.resize(false)?;
                self.taskbar_order_pending = true;
            }
            WindowEvent::Winit(WinitEvent::Occluded(false)) => self.invalidate(),
            WindowEvent::Winit(WinitEvent::Focused(focused)) => {
                self.focused = focused;
                self.taskbar_order_pending = focused;
                if !focused && self.stacked_under_taskbar.is_some() {
                    self.sync_taskbar_order();
                }
                if !focused {
                    self.renderer.reset_cursor_animation();
                    self.flush_keyboard(true)?;
                    if self.exit {
                        return Ok(());
                    }
                    self.release_kitty_keys()?;
                    self.shortcuts.borrow_mut().leader_deadline = None;
                    self.modifiers = Modifiers::default();
                    self.super_pressed = false;
                    self.cancel_pointer();
                    self.keyboard.reset_focus();
                    crate::keyboard::cancel_ime_composition(self.hwnd);
                }
                self.timers.blink.stop();
                self.invalidate();
                self.session.focus(focused)?;
                self.keyboard.clear_surrogate();
            }
            WindowEvent::Winit(WinitEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            }) => {
                if !self.overlay.is_copy_mode()
                    && !is_synthetic
                    && event.state == winit::event::ElementState::Pressed
                {
                    self.clear_wheel_animation();
                }
                self.keyboard(event, is_synthetic)?;
            }
            WindowEvent::Winit(WinitEvent::Ime(event)) => {
                if !self.overlay.is_copy_mode() {
                    self.clear_wheel_animation();
                }
                self.ime(event)?;
            }
            WindowEvent::Winit(WinitEvent::Moved(_))
            | WindowEvent::Message(WM_DISPLAYCHANGE, _, _) => {
                self.update_refresh_rate(matches!(event, WindowEvent::Message(..)));
                self.webview_parent_moved();
                self.taskbar_order_pending = true;
                self.invalidate();
                if self.pointer.has_hover() {
                    self.refresh_hover_position();
                    self.invalidate();
                }
                if self.keyboard.composing {
                    self.invalidate();
                }
            }
            WindowEvent::Message(WM_SETTINGCHANGE, _, _) => {
                if !crate::window_state::apply_setting_change(
                    &mut self.animations_enabled,
                    &mut self.split_transition,
                    &mut self.renderer,
                ) {
                    self.settle_wheel_animation();
                }
                self.invalidate();
            }
            WindowEvent::Message(crate::session_wire::SESSION_CHANGED_MESSAGE, _, _) => (),
            WindowEvent::Message(id, wp, lp) => {
                if !self.overlay.is_copy_mode() {
                    self.clear_wheel_animation();
                }
                self.native_keyboard(id, wp, lp)?;
            }
            WindowEvent::Winit(_) => (),
        }
        Ok(())
    }

    fn reset_for_minimize(&mut self) {
        crate::window_state::reset_minimized_motion(
            &mut self.chrome,
            &mut self.timers.blink,
            &mut self.split_transition,
            &mut self.presented_split,
            &mut self.renderer,
        );
        self.timers.clear_image();
        self.cancel_wheel_animation();
    }

    pub(super) fn resize(&mut self, refit: bool) -> Result<()> {
        let (w, h) = self.window.inner_size().into();
        let dpi = window_dpi(&self.window);
        self.update_socket_panes();
        if self.window.is_minimized() == Some(true) {
            self.reset_for_minimize();
            self.place_webview((0, 0));
            return Ok(());
        }
        let geometry_changed = (w, h, dpi) != self.size;
        if geometry_changed || refit {
            self.cancel_wheel_animation();
        }
        if w == 0 || h == 0 || (!refit && !geometry_changed) {
            self.place_webview((w, h));
            return Ok(());
        }
        // When maximize and fullscreen share the same client rectangle, keep
        // the grid origin through the transition and subsequent font changes.
        if geometry_changed || self.window.fullscreen().is_none() {
            self.renderer
                .set_fullscreen_layout(self.window.fullscreen().is_some());
        }
        self.renderer.resize(w, h, dpi)?;
        self.size = (w, h, dpi);
        let cell_size = self.renderer.cell_size();
        let cells = grid_for_client(&self.renderer, w, h);
        self.grid_cells = cells;
        self.session.resize_all(cells, cell_size)?;
        let rect = self.session.active_rect();
        self.cells = (rect.w.max(2), rect.h.max(1));
        self.check_split_layout();
        if self.pointer.has_hover() {
            self.refresh_hover_position();
        }
        self.place_webview((w, h));
        self.invalidate();
        Ok(())
    }

    pub(super) fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            self.reset_for_minimize();
            return Ok(());
        }
        self.advance_wheel_frame(Instant::now());
        if self.pointer.has_hover() {
            self.refresh_hover_position();
        }
        let overscan = self.scroll_phase_enabled(self.session.active_id());
        let (mut frame, mut link_cursor) = if let Some(search) = self.overlay.search_mut() {
            (self.session.search_snapshot(search), false)
        } else if let Some((col, row)) = self.pointer.hovered_in_pane(self.session.active_id())
            && !self.overlay.is_active()
            && !self.pointer.is_dragging()
        {
            self.session.displayed_frame_at_pointer(col, row, overscan)
        } else {
            (self.session.frame_with_overscan(overscan), false)
        };
        if let Some((id, (col, row))) = self.pointer.hovered_other_pane(self.session.active_id())
            && let Some(session) = self.session.session(id)
            && !self.pointer.has_terminal_gesture()
        {
            link_cursor = !session.display_modes().mouse_reporting
                && session.displayed_pointer_is_link(col, row);
        }
        let tabs: Vec<_> = self
            .session
            .tab_info()
            .enumerate()
            .map(|(index, tab)| crate::status_line::TabLabel {
                index,
                active: tab.active,
                directory: tab.summary.directory,
                program: tab.summary.program,
                program_status: tab.summary.program_status,
                progress: tab.summary.progress,
                ssh_host: tab.summary.ssh_host,
            })
            .collect();
        if self.pointer.update_link_cursor(link_cursor) {
            self.window.set_cursor(if link_cursor {
                CursorIcon::Pointer
            } else {
                CursorIcon::Text
            });
        }
        // Before composing: WebViews clip against the current title bar overlay.
        let chrome_frame = crate::chrome::ChromeFrame {
            tabs: &tabs,
            options: self.options.status_line,
            foreground: self.options.palette.foreground.unwrap_or(frame.default_fg),
            dpi: self.size.2,
            maximized: self.window.is_maximized(),
            title_bar: self.title_bar_enabled(),
            animate: self.animations_enabled,
        };
        self.chrome.paint(
            &mut self.renderer,
            (self.size.0, self.size.1),
            chrome_frame,
            Instant::now(),
        );
        let program_status = tabs
            .iter()
            .find(|tab| tab.active)
            .and_then(|tab| tab.program_status.as_deref());
        let ssh_host = self.session.active_ssh_host().map(SshHost::as_str);
        if let Some(title) = self.title.update(&frame.title, program_status, ssh_host) {
            self.window.set_title(&title);
        }
        self.color_frame_selection(&mut frame);
        if let Some(palette) = self.overlay.palette() {
            palette.draw(&mut frame);
        }
        self.draw_search_overlay(&mut frame);
        if let Some(preedit) = &self.keyboard.preedit {
            preedit.paint(&mut frame, self.options.palette.compose_cursor);
        }
        self.present_panes(frame)
    }
}
