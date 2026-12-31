//! GUI for an attached session. Only the server owns the terminal processes.
mod clipboard;
mod config;
mod dnd;
mod events;
mod history;
mod keyboard;
mod modal;
mod palette;
mod pointer;
mod program;
mod reconnect;
mod scene;
mod script;
mod sidebar;
mod surfaces;
mod view_control;
mod wheel;

use crate::host::{
    motion::{SplitTransition, client_animations_enabled},
    split_motion::SplitFrame,
};
use crate::{
    config::{SHELL_CALLBACK_BUDGET, SHELL_CALLBACKS_PER_WAKE},
    dnd::DndHub,
    gui::{hwnd, window_dpi as dpi},
    host::{Wake, WindowEvent as GuiEvent, dropped_files::FileDrag, grid_for_client},
    input_state::Blink,
    keyboard::{Keyboard, LeaderImeGate, ShortcutState, cancel_ime_composition},
    options::Options,
    session_client::{SessionClient, WindowConnection, WindowUpdate},
    session_wire::{
        ClipboardReadPrompt, Command, Input, PaneEvent, SESSION_CHANGED_MESSAGE,
        SHELL_EVENT_QUEUE_CAPACITY,
    },
    status_line::WindowTitle,
};
use anyhow::{Context, Result};
use laztty_render::{GridPlacement, Renderer};
use scene::Scene;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, WM_DISPLAYCHANGE, WM_SETTINGCHANGE,
};
use winit::{event::WindowEvent, event_loop::EventLoopProxy, window::Window};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    grid: (u16, u16),
    cell_px: (u32, u32),
}

struct VisualHost {
    // Field order is drop order: WebView controllers release before the renderer's composition target.
    surfaces: surfaces::Surfaces,
    renderer: Renderer,
}

impl VisualHost {
    fn webview_focused(&self) -> bool {
        self.surfaces.focused()
    }
}

pub(crate) struct AttachedWindow {
    animations_enabled: bool,
    frame_interval: Duration,
    split_transition: Option<SplitTransition>,
    presented_split: Option<SplitFrame>,
    queued: Arc<AtomicBool>,
    output_proxy: EventLoopProxy<Wake>,
    config: config::Config,
    modal: modal::ModalState,
    visual: VisualHost,
    pub(crate) window: Arc<Window>,
    pub(crate) stacked_under_taskbar: Option<windows_sys::Win32::Foundation::HWND>,
    super_pressed: bool,
    client: WindowConnection,
    link: Option<reconnect::Link>,
    options: Options,
    scene: Option<Scene>,
    split_buffers: crate::host::compose::SplitBuffers,
    shortcut: std::rc::Rc<std::cell::RefCell<ShortcutState>>,
    keys: Keyboard,
    ime_gate: std::rc::Rc<LeaderImeGate>,
    pointer: pointer::Pointer,
    file_drag: FileDrag,
    dnd: Arc<DndHub>,
    kitty_dnd_enabled: bool,
    chrome: crate::chrome::WindowChrome,
    title: WindowTitle,
    notice: Option<(String, Instant)>,
    shell_events: VecDeque<PaneEvent>,
    cursor_color: Option<laztty_terminal_api::Rgb>,
    blink: Blink,
    pub(crate) focused: bool,
    size: (u32, u32, u32),
    last_resize: Option<Geometry>,
    displayed_layout: Option<u64>,
    retrying_present: bool,
    software_retry: Option<Instant>,
    wheel: wheel::Wheel,
    zoom: i32,
    clipboard_reads: clipboard::ReadGate<ClipboardReadPrompt>,
    program_prompt: Option<crate::session_wire::ProgramPrompt>,
    review_focus: program::ReviewFocus,
    resume_review: Option<crate::config::ResumeReview>,
    script_view: crate::config::ScriptView,
    session_name: Option<String>,
    sidebar_shared: std::rc::Rc<std::cell::RefCell<sidebar::SidebarShared>>,
    sidebar_active: bool,
}

impl AttachedWindow {
    pub(crate) fn progress(&self) -> Option<laztty_terminal_api::TerminalProgress> {
        self.scene
            .as_ref()
            .and_then(|scene| scene.active_frame()?.progress)
    }

    pub(crate) fn webview_focused(&self) -> bool {
        self.visual.webview_focused()
    }

    fn attachment_foreground(&self) -> bool {
        // Moving focus to the controller sends WM_KILLFOCUS to the terminal
        // HWND, even though the same top-level window remains foreground.
        hwnd(&self.window).is_ok_and(|handle| {
            // SAFETY: Neither query has preconditions. A non-input desktop
            // can lack a foreground HWND while the thread has an active one.
            unsafe {
                events::attachment_active(
                    handle,
                    GetForegroundWindow(),
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow(),
                )
            }
        })
    }

    pub(crate) fn leader_deadline(&self) -> Option<Instant> {
        self.shortcut.borrow().leader_deadline
    }

    fn start_connection(
        client: SessionClient,
        proxy: &EventLoopProxy<Wake>,
        dnd: Option<Arc<DndHub>>,
    ) -> Result<(WindowConnection, Arc<AtomicBool>)> {
        let queued = Arc::new(AtomicBool::new(false));
        let pending = queued.clone();
        let proxy = proxy.clone();
        let connection = client.start(
            move || {
                if !pending.swap(true, Ordering::AcqRel) {
                    let _ = proxy.send_event(Wake::Output);
                }
            },
            dnd,
        )?;
        Ok((connection, queued))
    }

    pub(crate) fn create(
        window: Arc<Window>,
        renderer: Renderer,
        mut options: Options,
        mut client: SessionClient,
        proxy: &EventLoopProxy<Wake>,
        ime_gate: std::rc::Rc<LeaderImeGate>,
    ) -> Result<Self> {
        let link = client.remote.clone().map(reconnect::Link::new);
        let watch_notice = client.watch_view(hwnd(&window)? as usize as u64)?;
        let dnd_proxy = proxy.clone();
        let dnd = DndHub::new(move || {
            let _ = dnd_proxy.send_event(Wake::KittyDnd);
        });
        let kitty_dnd_enabled = client.supports_kitty_dnd();
        let (client, queued) = Self::start_connection(client, proxy, Some(dnd.clone()))?;
        let focused = window.has_focus();
        if focused {
            client.focus(true);
        }
        let session_name = client.session_name().map(str::to_owned);
        let sidebar_shared = std::rc::Rc::new(std::cell::RefCell::new(sidebar::SidebarShared {
            handlers: options.shell_handlers.clone(),
            failures: 0,
            disabled: false,
            error: None,
            renders: 0,
            config_path: options.config_path.clone(),
            retry: None,
        }));
        let (w, h) = window.inner_size().into();
        let dpi = dpi(&window);
        let mut state = Self {
            animations_enabled: client_animations_enabled(options.disable_motion),
            frame_interval: crate::gui::monitor_interval(&window),
            split_transition: None,
            presented_split: None,
            stacked_under_taskbar: None,
            super_pressed: false,
            queued,
            output_proxy: proxy.clone(),
            config: config::Config::watch(&options, proxy),
            modal: Default::default(),
            visual: VisualHost {
                surfaces: Default::default(),
                renderer,
            },
            window,
            client,
            link,
            shortcut: std::rc::Rc::new(std::cell::RefCell::new(ShortcutState::new(
                options.keys.clone(),
            ))),
            resume_review: options.resume_review.take(),
            options,
            scene: None,
            split_buffers: Default::default(),
            keys: Keyboard::default(),
            ime_gate,
            pointer: pointer::Pointer::default(),
            file_drag: FileDrag::default(),
            dnd,
            kitty_dnd_enabled,
            chrome: Default::default(),
            title: WindowTitle::default(),
            notice: None,
            shell_events: VecDeque::new(),
            cursor_color: None,
            blink: Blink::default(),
            focused,
            size: (w, h, dpi),
            last_resize: None,
            displayed_layout: None,
            retrying_present: false,
            software_retry: None,
            wheel: wheel::Wheel::default(),
            zoom: 0,
            clipboard_reads: Default::default(),
            program_prompt: None,
            review_focus: program::ReviewFocus::default(),
            script_view: Default::default(),
            session_name,
            sidebar_shared,
            sidebar_active: false,
        };
        let waker = Self::script_waker(proxy);
        state.options.shell_handlers.set_waker(Some(waker));
        if let Some(message) = watch_notice {
            state.show_notice(format!("Session update notifications: {message}"));
        }
        state.sync_sidebar_config(false);
        state.resize()?;
        state.sync_script_state();
        state.poll_script(Instant::now());
        Ok(state)
    }

    pub(crate) fn dispatch(&mut self, event: GuiEvent) -> Result<(bool, Option<Instant>)> {
        // Presentation also needs its timer while remote input is paused.
        if crate::input_state::take_due(&mut self.software_retry, Instant::now()) {
            self.window.request_redraw();
        }
        if let Some(result) = self.dispatch_connection(&event)? {
            return Ok(result);
        }
        let taskbar = events::update_taskbar(&event);
        let ended = match event {
            GuiEvent::MouseButtonAt(state, button, point) => {
                self.mouse_button_at(state, button, point);
                false
            }
            GuiEvent::Message(SESSION_CHANGED_MESSAGE, _, _) => {
                self.client.refresh();
                false
            }
            GuiEvent::Message(WM_SETTINGCHANGE, _, _) => {
                // The window keeps a dark frame, so winit sends no ThemeChanged.
                // Read the app mode again instead.
                self.set_appearance(crate::options::system_appearance())?;
                if !crate::window_state::apply_setting_change(
                    &mut self.animations_enabled,
                    self.options.disable_motion,
                    &mut self.split_transition,
                    &mut self.visual.renderer,
                ) {
                    self.settle_wheel();
                }
                self.window.request_redraw();
                false
            }
            GuiEvent::Message(WM_DISPLAYCHANGE, _, _) => {
                self.frame_interval = crate::gui::monitor_interval(&self.window);
                false
            }
            GuiEvent::Message(id, wp, lp) => {
                self.native_key_message(id, wp, lp)?;
                false
            }
            GuiEvent::FlushKeyboard => {
                self.flush_keyboard(true)?;
                false
            }
            GuiEvent::Wake(Wake::ConfigChanged) => {
                self.config.arm();
                false
            }
            GuiEvent::Wake(Wake::WebView) => {
                self.poll_surfaces()?;
                if !self.focused {
                    self.client.focus(self.attachment_foreground());
                }
                false
            }
            GuiEvent::Wake(Wake::PointerCancelled) => {
                // winit releases capture inside a button-up before dispatching
                // the release, and can leave that event buffered behind a
                // RedrawRequested. Check capture only after buffered input has
                // drained so a normal release clears held buttons first.
                let _ = self.output_proxy.send_event(Wake::PointerCancelCheck);
                false
            }
            GuiEvent::Wake(Wake::PointerCancelCheck) => {
                self.cancel_lost_capture()?;
                false
            }
            GuiEvent::Wake(Wake::Output) => {
                self.queued.store(false, Ordering::Release);
                let ended = match self.update_from_server() {
                    Err(e) if self.client.closed() && self.link.is_some() => {
                        self.lost(e)?;
                        return Ok((false, Some(Instant::now())));
                    }
                    result => result?,
                };
                if !ended {
                    self.apply_view_action()?;
                    self.receive_surfaces();
                    self.collect_program_prompt();
                    self.decide_clipboard_reads()?;
                    self.poll_shell_events();
                }
                ended
            }
            GuiEvent::Wake(Wake::Script) => {
                self.poll_script(Instant::now());
                false
            }
            GuiEvent::NonClientMove(point) => {
                self.chrome_pointer(Some(point));
                false
            }
            GuiEvent::NonClientLeave => {
                self.chrome_pointer(None);
                false
            }
            GuiEvent::MaximizeButton => {
                if let Ok(hwnd) = crate::gui::hwnd(&self.window) {
                    crate::chrome::press_window_button(
                        &self.window,
                        hwnd,
                        crate::chrome::WindowButton::Maximize,
                    );
                }
                false
            }
            GuiEvent::Wake(Wake::KittyDnd) => {
                self.handle_dnd_events();
                false
            }
            GuiEvent::Winit(event @ (WindowEvent::CloseRequested | WindowEvent::Destroyed)) => {
                tracing::debug!(target: "laztty::window_lifetime", reason = "native_close", ?event);
                true
            }
            GuiEvent::Winit(event) => {
                self.event(event)?;
                false
            }
            _ => false,
        };
        if taskbar && !ended {
            self.sync_taskbar_order();
        }
        Ok((ended, self.check_timers(Instant::now())))
    }

    /// Apply the clipboard read policy to queries from the server, after the
    /// snapshot that came with them selected the active pane.
    fn decide_clipboard_reads(&mut self) -> Result<()> {
        let answered = self.clipboard_reads.poll();
        let immediate = self.client.take_clipboard_read().and_then(|prompt| {
            let eligible = self.window.has_focus() && self.active_terminal() == Some(prompt.pane);
            let queued = self.queued.clone();
            let proxy = self.output_proxy.clone();
            self.clipboard_reads
                .offer(self.options.clipboard_read, eligible, prompt, || {
                    clipboard::ask(move || {
                        if !queued.swap(true, Ordering::AcqRel) {
                            let _ = proxy.send_event(Wake::Output);
                        }
                    })
                })
        });
        for (prompt, allowed) in answered.into_iter().chain(immediate) {
            // The dialog may have taken the focus; the pane must still be shown.
            let text = if allowed && self.active_terminal() == Some(prompt.pane) {
                crate::clipboard::get(hwnd(&self.window)?)
            } else {
                None
            };
            self.client.answer_clipboard_read(prompt.id, text);
        }
        Ok(())
    }

    fn update_images(&mut self) {
        if let Some(scene) = &mut self.scene
            && self.client.update_images(scene.revision, |id, images| {
                if let Some(pane) = scene.panes.iter_mut().find(|p| p.placement.id == id) {
                    pane.frame.images = images;
                }
            })
        {
            self.window.request_redraw();
        }
    }

    fn update_from_server(&mut self) -> Result<bool> {
        self.receive_link();
        if let Some(text) = self
            .client
            .take_clipboard(self.options.clipboard_write && self.window.has_focus())
        {
            crate::clipboard::write_from_terminal(hwnd(&self.window)?, &text);
        }
        if let Some(text) = self.client.take_copied_output() {
            crate::clipboard::set(hwnd(&self.window)?, &text);
        }
        if let Some(message) = self.client.take_notice() {
            self.show_notice(message);
        }
        let Some(snapshot) = self.client.take_update() else {
            self.update_images();
            return Ok(false);
        };
        let WindowUpdate::Snapshot(mut snapshot) =
            snapshot.context("connection to the session server was lost")?
        else {
            tracing::debug!(target: "laztty::window_lifetime", reason = "session_ended");
            return Ok(true);
        };
        if self.awaiting_snapshot() {
            if let Some(old) = self.scene.take() {
                for pane in old.panes {
                    self.visual.renderer.forget_pane_images(pane.placement.id);
                }
            }
            self.displayed_layout = None;
            self.link.as_mut().unwrap().state = reconnect::State::Paint;
        }
        if self
            .scene
            .as_ref()
            .is_some_and(|scene| scene.revision > snapshot.revision)
        {
            return Ok(false);
        }
        self.receive_pane_events(std::mem::take(&mut snapshot.shell_events));
        let next = Scene::decode(snapshot, self.scene.as_mut())?;
        self.wheel_scene_changed(&next);
        self.update_split(&next);
        let former = self.active_pane();
        let former_terminal = self.active_terminal();
        if let Some(previous) = &self.scene {
            for pane in &previous.panes {
                if !next.contains(pane.placement.id) {
                    self.file_drag.forget_pane(pane.placement.id);
                    self.visual.renderer.forget_pane_images(pane.placement.id);
                }
            }
        }
        self.sync_surfaces(&next);
        self.scene = Some(next);
        self.update_images();
        if former.is_none() {
            self.update_surface_shortcuts();
        }
        if former != self.active_pane() || former_terminal != self.active_terminal() {
            self.surface_pane_changed();
            self.pointer_focus_changed();
            self.clipboard_reads.cancel();
            self.close_history(history::Transition::PaneSwitch);
            if let Ok(handle) = hwnd(&self.window) {
                self.keys.cancel_composition(handle);
            } else {
                self.keys.reset_composition();
            }
            self.shortcut.borrow_mut().leader_deadline = None;
            self.blink.stop();
            if self.focused {
                if let Some(former) = former
                    && Some(former) != self.active_pane()
                    && self
                        .scene
                        .as_ref()
                        .is_some_and(|scene| scene.placements().any(|pane| pane.id == former))
                {
                    self.input_at(former, Input::Focus(false));
                }
                self.input(Input::Focus(true));
            }
        }
        self.sync_script_state();
        self.window.request_redraw();
        Ok(false)
    }

    fn receive_pane_events(&mut self, events: Vec<PaneEvent>) {
        for event in events {
            match &event.event {
                laztty_terminal_api::ShellEvent::DesktopNotification { title, body } => {
                    if let Ok(handle) = hwnd(&self.window) {
                        crate::host::notification::show(handle, title, body);
                    }
                }
                _ if self.shell_events.len() < SHELL_EVENT_QUEUE_CAPACITY => {
                    self.shell_events.push_back(event)
                }
                _ => {}
            }
        }
    }

    fn poll_shell_events(&mut self) {
        if !self.focused {
            self.shell_events.clear();
            return;
        }
        let deadline = Instant::now() + SHELL_CALLBACK_BUDGET;
        for _ in 0..SHELL_CALLBACKS_PER_WAKE {
            let Some(event) = self.shell_events.pop_front() else {
                return;
            };
            if self.active_terminal() == Some(event.pane_id) {
                let outcome = {
                    let empty = laztty_terminal_api::UserVars::default();
                    let vars = self
                        .scene
                        .as_ref()
                        .and_then(|scene| scene.active_frame())
                        .map_or(&empty, |frame| &frame.user_vars);
                    self.options.shell_handlers.dispatch(&event, vars)
                };
                let error = outcome.error;
                let async_pending = outcome.async_pending;
                self.run_script_actions(
                    outcome.actions,
                    Some(event.pane_id),
                    "Shell event handler",
                );
                if let Some(error) = error {
                    self.show_notice(format!("Shell event handler: {error:#}"));
                }
                self.script_state_changed();
                if async_pending {
                    self.poll_script(Instant::now());
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        if !self.shell_events.is_empty() && !self.queued.swap(true, Ordering::AcqRel) {
            let _ = self.output_proxy.send_event(Wake::Output);
        }
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        match event {
            WindowEvent::RedrawRequested => self.paint()?,
            WindowEvent::Occluded(false) => self.window.request_redraw(),
            WindowEvent::Moved(_) => {
                self.visual.surfaces.parent_moved();
                self.frame_interval = crate::gui::monitor_interval(&self.window)
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.resize()?,
            WindowEvent::Focused(focused) => {
                // A stale modal blur must neither revoke a queued decision
                // nor clear local focus and forward a false focus-out to the PTY.
                let Some(input) = self.focus_event(focused) else {
                    return Ok(());
                };
                // Moving focus to this window's WebView keeps the attachment active.
                let handoff = !focused && self.attachment_foreground();
                self.client.focus(focused || handoff);
                if !focused {
                    self.cancel_program_prompt();
                    self.cancel_wheel();
                    self.visual.renderer.reset_cursor_animation();
                    self.flush_keyboard(true)?;
                    self.release_keys();
                    if let Ok(handle) = hwnd(&self.window) {
                        cancel_ime_composition(handle);
                    }
                    // MoveFocus can take the host's keyboard focus between
                    // a WebView button down and up, before GotFocus arrives.
                    // Capture loss and the controller's own LostFocus still
                    // cancel the drag when it actually leaves the attachment.
                    if self.visual.surfaces.cancel_pointer_on_host_blur(handoff) {
                        self.release_pointer();
                    }
                    self.shortcut.borrow_mut().leader_deadline = None;
                    self.blink.stop();
                }
                self.input(input);
                self.sync_script_state();
                self.window.request_redraw();
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if events::key_interrupts_wheel(self.copying(), event.state, is_synthetic) {
                    self.cancel_wheel();
                }
                self.keyboard(event, is_synthetic)?;
            }
            WindowEvent::Ime(event) => self.ime(event)?,
            WindowEvent::ModifiersChanged(modifiers) => self.set_modifiers(modifiers.state()),
            WindowEvent::CursorEntered { .. } => self.enter_pointer(),
            WindowEvent::CursorMoved { position, .. } => self.move_pointer(position),
            WindowEvent::CursorLeft { .. } => self.leave_pointer(),
            WindowEvent::MouseInput { state, button, .. } => self.mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.mouse_wheel(delta)?,
            _ => (),
        }
        Ok(())
    }

    fn resize(&mut self) -> Result<()> {
        let (w, h) = self.window.inner_size().into();
        if w == 0 || h == 0 || self.window.is_minimized() == Some(true) {
            self.cancel_wheel();
            self.hide_sidebar_ui();
            crate::window_state::reset_minimized_motion(
                &mut self.chrome,
                &mut self.blink,
                &mut self.split_transition,
                &mut self.presented_split,
                &mut self.visual.renderer,
            );
            return Ok(());
        }
        let dpi = dpi(&self.window);
        if self.size != (w, h, dpi) {
            self.visual.renderer.resize(w, h, dpi)?;
            self.size = (w, h, dpi);
            self.displayed_layout = None;
        }
        if self.remote_paused() && self.client.closed() {
            self.window.request_redraw();
            return Ok(());
        }
        let cell_px = self.visual.renderer.cell_size();
        let grid = grid_for_client(&self.visual.renderer, w, h);
        let desired = Geometry { grid, cell_px };
        if self.last_resize != Some(desired) || self.displayed_layout.is_none() {
            self.cancel_wheel();
            self.split_transition = None;
            self.presented_split = None;
            self.visual.renderer.reset_cursor_animation();
        }
        if self.last_resize != Some(desired) && self.send(Command::Resize { grid, cell_px }) {
            self.last_resize = Some(desired);
        }
        self.place_sidebar_ui();
        self.sync_script_state();
        self.window.request_redraw();
        Ok(())
    }

    fn body_grid(&self) -> GridPlacement {
        crate::host::compose::body_grid(&self.visual.renderer, (self.size.0, self.size.1))
    }

    fn active_pane(&self) -> Option<u64> {
        self.scene.as_ref().map(|scene| scene.active)
    }

    fn active_terminal(&self) -> Option<u64> {
        let scene = self.scene.as_ref()?;
        scene.contains(scene.active).then_some(scene.active)
    }

    /// Sends input for the selected pane. After this window changes the tab or
    /// pane, the server resolves the target until a scene shows the change.
    fn input(&mut self, input: Input) {
        if let Some(pane) = self.active_pane() {
            let follow_selection = self.client.selection_pending();
            self.input_to(pane, follow_selection, input);
        }
    }

    fn input_at(&mut self, pane: u64, input: Input) {
        self.input_to(pane, false, input);
    }

    fn input_to(&mut self, pane: u64, follow_selection: bool, input: Input) {
        if self
            .scene
            .as_ref()
            .is_some_and(|scene| !scene.routes_input(pane, follow_selection, &input))
        {
            return;
        }
        if matches!(
            input,
            Input::Text(_)
                | Input::CommitCharacters(_)
                | Input::ImeCommit(_)
                | Input::Paste(_)
                | Input::Key(..)
                | Input::Scroll(_)
                | Input::ScrollByPrompt(_)
        ) || matches!(&input, Input::Physical { event, .. } if event.action != laztty_terminal_api::KeyAction::Release)
        {
            self.cancel_wheel();
        }
        self.send(Command::Input {
            pane,
            input,
            follow_selection,
        });
    }

    fn send(&mut self, command: Command) -> bool {
        if command.needs_layout() && !self.layout_displayed() {
            if !matches!(command, Command::Input { .. }) {
                self.show_notice("The session layout is updating");
            }
            return false;
        }
        match self.client.send(command) {
            Ok(()) => true,
            Err(error) => {
                self.show_notice(error.to_string());
                false
            }
        }
    }

    fn layout_displayed(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(|scene| self.displayed_layout == Some(scene.layout_revision))
    }

    fn show_notice(&mut self, message: impl Into<String>) {
        let message = message
            .into()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(180)
            .collect();
        self.notice = Some((message, Instant::now() + Duration::from_secs(3)));
        self.refresh_title();
    }

    fn check_timers(&mut self, now: Instant) -> Option<Instant> {
        if crate::input_state::take_due(&mut self.config.deadline, now) {
            self.reload(false);
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, deadline)| now >= *deadline)
        {
            self.notice = None;
            self.title = WindowTitle::default();
            self.window.set_title("laztty");
            self.refresh_title();
        }
        let wheel_deadline = self.wheel_timer(now);
        let hwnd = self.hwnd_for_chrome();
        if self.shortcut.borrow_mut().expire_leader(now) {
            self.window.request_redraw();
        }
        self.run_deferred_keys();
        self.poll_sidebar_retry(now);
        if self
            .options
            .shell_handlers
            .deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            self.poll_script(now);
        }
        if crate::window_state::tick_common_timers(
            now,
            &mut self.chrome,
            &mut self.blink,
            &mut self.shortcut.borrow_mut().leader_deadline,
            &mut self.split_transition,
            &mut self.visual.renderer,
            || hwnd.and_then(crate::chrome::cursor_in_client),
        ) {
            self.window.request_redraw();
        }
        let common = crate::window_state::min_common_deadline(
            now,
            self.frame_interval,
            &self.chrome,
            &self.blink,
            self.shortcut.borrow().leader_deadline,
            self.split_transition.as_ref(),
            &self.visual.renderer,
        );
        [
            common,
            self.config.deadline,
            wheel_deadline,
            self.software_retry,
            self.selection_timer(now),
            self.notice.as_ref().map(|(_, deadline)| *deadline),
            self.sidebar_retry_at(),
            self.options.shell_handlers.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn hwnd_for_chrome(&self) -> Option<windows_sys::Win32::Foundation::HWND> {
        hwnd(&self.window).ok()
    }

    fn refresh_title(&mut self) {
        if let Some((message, _)) = &self.notice {
            self.window.set_title(&format!("laztty — {message}"));
        } else if let Some(scene) = self.scene.as_ref()
            && let Some(title) = self.title.update(
                scene.active_title(),
                scene.program_status(),
                scene.ssh_host(),
            )
        {
            self.window.set_title(&title);
        }
    }
}
