use laztty_core::lock_or_recover;
mod control;
pub(super) mod history;
mod program;
pub(super) use program::ShellImage;
mod recovery;
mod save;
mod shutdown;
#[cfg(test)]
mod surface_wire;

use super::{
    Access, PaneSlot, SessionKey, SessionMux, Wake,
    clipboard::Clipboard,
    dnd::DndOutbox,
    input,
    launch::{Geometry, SpawnContext},
    persistence::Writer,
    view::{EncodedPaneCells, Location, UpdateWindow, View, ViewWake, fallback_index, tab_order},
};
use crate::session_wire::PaneDnd;
use crate::{
    host::dropped_files::shell_paste_text,
    session_frame::{
        CELL_CACHE_BYTES, CellEpoch, EncodedCells, MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES,
        WireFrame, WireImageMetaCache, WireImageSent,
    },
    session_wire::{
        ClipboardReadPrompt, ClipboardWrite, Command, Control, ControlReply, DormantPane,
        DormantState, Input, Launch, PaneEvent, PaneFrame, Reply, SHELL_EVENT_QUEUE_CAPACITY,
        ScrollAck, ShellEventFilter, Snapshot, TabSummary, WheelScroll,
    },
};
use anyhow::{Context, Result, ensure};
use laztty_core::{DndEvent, DndInput, Frame, FrameHistory, KittyDropStatus};
use laztty_session::{
    Direction, EndOutcome, FIRST_PANE_ID, PaneId, PaneKind, PanePlacement, PaneProgram, SshHost,
    TabId, ValidatedMux,
};
use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

pub(super) enum PollOutcome {
    Snapshot {
        snapshot: Snapshot,
        sent_assets: Vec<WireImageSent>,
    },
    Unchanged {
        image_deadline: Option<Instant>,
    },
    Ended,
}

pub(super) struct Session {
    key: SessionKey,
    wake: Wake,
    frozen: std::sync::atomic::AtomicBool,
    active_policy: Arc<super::resume::Policy>,
    frozen_records: Mutex<Option<super::persistence::Candidates>>,
    id: String,
    live: Mutex<Option<Live>>,
    writer: Option<Writer>,
    deletion: Mutex<()>,
    #[cfg(test)]
    shell_starts: std::sync::atomic::AtomicUsize,
    /// Kept outside `live` so terminal workers never wait for the session lock.
    dnd: DndOutbox,
}

struct Live {
    recovery: Option<recovery::Recovery>,
    programs: program::Programs,
    mux: SessionMux,
    launch: SpawnContext,
    clipboard: Clipboard,
    dnd: DndOutbox,
    geometry: Geometry,
    last: Location,
    views: BTreeMap<u64, View>,
    size_owner: Option<u64>,
    layout_revision: u64,
}

pub(super) struct Services {
    pub resume: super::resume::Policy,
    pub clipboard: Clipboard,
}

impl Session {
    pub fn open(
        wake: Wake,
        id: String,
        mut launch: Launch,
        services: Services,
        layout: Option<ValidatedMux<()>>,
        mut writer: Option<Writer>,
        recovered: bool,
    ) -> Result<Self> {
        let key = wake.key().clone();
        let session_wake = wake.clone();
        let resume = Arc::new(services.resume);
        if let Some(writer) = &writer {
            writer.notify_on_deletion(wake.clone());
        }
        let ssh_host = launch.ssh_host.take();
        let clipboard = services.clipboard;
        let dnd = DndOutbox::default();
        ensure!(
            !launch.program_resume || resume.keep_candidates(),
            "program resume requires a local session with workspace storage"
        );
        let mut recovery =
            recovered.then(|| recovery::Recovery::new(writer.as_mut(), resume.keep_candidates()));
        let (mut launch, argv, geometry) = SpawnContext::new(
            wake,
            &id,
            launch,
            clipboard.clone(),
            dnd.clone(),
            resume.clone(),
        )?;
        let mux = if let Some(layout) = layout {
            // Construct the whole layout before starting any visible shell.
            SessionMux::restore(layout, geometry.grid, |pane, kind, ()| {
                if let Some(recovery) = &mut recovery {
                    recovery.register(pane, kind);
                }
                let program = match kind {
                    PaneKind::Local => PaneProgram::Local(String::new()),
                    PaneKind::SshPlaceholder => PaneProgram::SshPlaceholder,
                };
                (PaneSlot::Dormant, program)
            })
        } else {
            let cwd = launch.directory.clone();
            let (terminal, program, source) =
                launch.start(FIRST_PANE_ID, argv, ssh_host, &cwd, geometry)?;
            let mux = SessionMux::new(
                PaneSlot::Running(Box::new(terminal)),
                geometry.grid,
                cwd,
                program,
            );
            source.bind(mux.active_id(), &mut launch.surfaces);
            mux
        };
        let last = Location::current(&mux);
        Ok(Self {
            key,
            wake: session_wake,
            active_policy: resume,
            frozen_records: Default::default(),
            frozen: Default::default(),
            id,
            writer,
            deletion: Mutex::default(),
            #[cfg(test)]
            shell_starts: Default::default(),
            live: Mutex::new(Some(Live {
                mux,
                recovery,
                programs: Default::default(),
                launch,
                clipboard,
                dnd: dnd.clone(),
                geometry,
                last,
                views: BTreeMap::new(),
                size_owner: None,
                layout_revision: 1,
            })),
            dnd,
        })
    }

    pub(super) fn save_initial(&self) -> Result<()> {
        if self.writer.is_some() {
            self.save_layout(self.lock_live(), true)?;
        }
        Ok(())
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn is_running(&self) -> bool {
        self.lock_live().is_some()
    }

    /// Acquire `self.live`, closing the session if a previous holder panicked
    /// mid-mutation (for example inside `Live::apply`) so a half-mutated
    /// multiplexer/view state is never reused.
    fn lock_live(&self) -> MutexGuard<'_, Option<Live>> {
        lock_live_or_close(&self.live, &self.id, |live| {
            live.wake_all();
            if let Some(writer) = &self.writer {
                writer.abandon();
            }
            drop(live);
        })
    }

    #[cfg(test)]
    pub(super) fn poison_live_for_test(&self) {
        let _guard = self.lock_live();
        panic!("interrupted mutation");
    }

    fn frozen(&self) -> bool {
        self.frozen.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn control(&self, operation: Control) -> Result<ControlReply> {
        let mut guard = self.lock_live();
        ensure!(!self.frozen(), "session is shutting down");
        let live = guard.as_mut().context("session has ended")?;
        let reply = live.control(operation)?;
        if matches!(
            &reply,
            ControlReply::Created { .. }
                | ControlReply::Focused { moved: true }
                | ControlReply::Resized { resized: true }
        ) {
            for window in live
                .views
                .values_mut()
                .filter_map(|view| view.window.as_mut())
            {
                window.notify();
            }
            self.save_layout(guard, matches!(reply, ControlReply::Created { .. }))?;
        }
        Ok(reply)
    }

    pub fn attach(&self, id: u64, supports_recovery: bool, access: Access) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            supports_recovery || live.recovery.is_none(),
            "update laztty to view a restored workspace"
        );
        let mut view = View::new(live.last, live.geometry, access);
        view.tab_summary_digest = tab_labels_digest(&live.mux, &view);
        live.views.insert(id, view);
        live.size_owner.get_or_insert(id);
        self.dnd.attach(id);
        live.launch.notify_ready();
        live.request_visible();
        Ok(())
    }

    pub fn view_wake(&self, id: u64) -> Option<Arc<ViewWake>> {
        self.lock_live()
            .as_ref()?
            .views
            .get(&id)
            .map(|view| Arc::clone(&view.wake))
    }

    pub fn detach(&self, id: u64) {
        self.dnd.detach(id);
        let mut guard = self.lock_live();
        let Some(live) = guard.as_mut() else { return };
        live.clipboard.detach(id);
        live.launch.surfaces.detach(id);
        live.launch.notify_ready();
        live.programs.detach(id);
        if let Some(view) = live.views.remove(&id) {
            view.wake.close();
            view.input.release(&live.mux, &live.views);
            if !view.shell_event_filter.is_empty() {
                live.update_watches();
            }
            live.mux.for_each(|terminal| {
                terminal.forget_attachment_viewport(id);
                // Tell the TUI that this window's drops and drags have ended.
                terminal.kitty_dnd_detach(id);
            });
        }
        if live.size_owner == Some(id) {
            live.size_owner = live.views.first_key_value().map(|(&owner, _)| owner);
            if let Some(owner) = live.size_owner {
                let preferred = live.views[&owner].preferred;
                if let Err(error) = live.apply_geometry(preferred) {
                    tracing::warn!("transfer session dimensions: {error:#}");
                }
            }
        }
    }

    pub fn subscribe_webviews(&self, id: u64, push: super::window::PushSink) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get_mut(&id).context("attachment has ended")?;
        live.launch.surfaces.subscribe(id, push);
        view.changed();
        live.launch.notify_ready();
        Ok(())
    }

    pub fn webview(&self, id: u64, request: crate::session_wire::PageRequest) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        // Clicks on inactive splits send FocusPane first. A delayed focus or
        // shortcut from the old pane must not regain control after a switch.
        use crate::{session_wire::PageAction, webview::NativePageEvent};
        if matches!(
            request.action,
            PageAction::Focus(true) | PageAction::Protocol(NativePageEvent::ForwardKey { .. })
        ) && live
            .views
            .get(&id)
            .is_none_or(|view| view.location.pane != request.pane)
        {
            return Ok(());
        }
        live.launch.surfaces.request(id, request, &live.mux)
    }

    pub fn focus_window(&self, id: u64, focused: bool, epoch: u64, transfer: bool) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get(&id).context("attachment has ended")?;
        if !live.launch.surfaces.focus(id, focused, epoch) {
            return Ok(());
        }
        live.launch.notify_ready();
        live.programs.focus(id, focused);
        live.clipboard
            .focus(id, view.location.pane, focused.then_some(epoch), transfer);
        view.wake.notify();
        Ok(())
    }

    pub fn take_clipboard(&self, id: u64) -> Option<ClipboardWrite> {
        self.lock_live().as_ref()?.clipboard.take(id)
    }

    pub fn offer_clipboard_read(&self, id: u64) -> Option<ClipboardReadPrompt> {
        self.lock_live().as_ref()?.clipboard.offer_read(id)
    }

    pub fn answer_clipboard_read(&self, id: u64, request: u64, text: Option<String>) {
        let (clipboard, wake) = match self.lock_live().as_ref() {
            Some(live) => (
                live.clipboard.clone(),
                live.views.get(&id).map(|view| Arc::clone(&view.wake)),
            ),
            None => return,
        };
        clipboard.answer_read(id, request, text);
        if let Some(wake) = wake {
            wake.notify();
        }
    }

    pub fn scroll(&self, id: u64, layout: u64, scroll: WheelScroll) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        live.apply_scroll(id, layout, scroll)
    }

    #[cfg(test)]
    pub(super) fn inspect_pane_for_test<T>(
        &self,
        pane: PaneId,
        inspect: impl FnOnce(&laztty_core::TerminalSession) -> T,
    ) -> T {
        let guard = self.lock_live();
        let terminal = guard.as_ref().unwrap().mux.terminal(pane).unwrap();
        inspect(terminal)
    }

    #[cfg(test)]
    pub(super) fn push_dnd_for_test(&self, owner: u64, pane: PaneId, event: DndEvent) {
        self.dnd.push(owner, pane, event);
    }

    pub fn take_dnd(&self, id: u64) -> Vec<PaneDnd> {
        self.dnd.take(id)
    }

    pub(super) fn link_at(
        &self,
        id: u64,
        point: crate::session_wire::LinkPoint,
    ) -> Option<(String, std::ops::RangeInclusive<usize>)> {
        let guard = self.lock_live();
        let live = guard.as_ref()?;
        let tab = live.views.get(&id)?.location.tab;
        live.mux.visible_rect_in(tab, point.pane)?;
        live.mux.terminal(point.pane)?.link_from_frame(
            point.col,
            point.row,
            point.offset,
            point.revision,
            point.preceding,
        )
    }

    pub fn watch_shell_events(&self, id: u64, filter: ShellEventFilter) -> Result<()> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        live.watch_shell_events(id, filter)
    }

    pub fn watch_view(&self, id: u64, hwnd: u64, peer_pid: u32) -> Result<()> {
        let window = UpdateWindow::new(hwnd, peer_pid)?;
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get_mut(&id).context("attachment has ended")?;
        view.window = Some(window);
        Ok(())
    }

    pub fn output_ready(&self) -> bool {
        let mut guard = self.lock_live();
        if self.frozen() {
            return false;
        }
        let Some(live) = guard.as_mut() else {
            return self.can_unregister();
        };
        let dirty_shell_views = live.collect_shell_events();
        let mut dirty_panes = Vec::new();
        live.update_surfaces(&mut dirty_panes);
        live.mux.for_each_pane(|pane_id, terminal| {
            if terminal.take_redraw() {
                dirty_panes.push(pane_id);
            }
        });
        live.return_to_shell();
        let previous_tabs = tab_order(&live.mux);
        let policy = live.launch.resume_policy();
        let outcome = live
            .mux
            .reap_exited_if(|pane| !live.programs.jobs.contains(&pane) && policy.can_reap(pane));
        let exited_panes = !outcome.panes().is_empty();
        let ended = live.finish_removal(outcome, &previous_tabs);
        if !exited_panes {
            live.notify_dirty_views(&dirty_panes, &dirty_shell_views);
            self.save_report(live);
            return false;
        }
        // This output thread serves every session. The writer wakes us again
        // once the final deletion is durable, without blocking other sessions.
        if ended {
            live.wake_all();
            self.enqueue_snapshot(None);
            *guard = None;
            self.can_unregister()
        } else {
            self.enqueue_snapshot(Some(live));
            false
        }
    }

    pub fn command(
        &self,
        id: u64,
        layout: Option<u64>,
        source: Option<PaneId>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        let mut guard = self.lock_live();
        let Some(live) = guard.as_mut() else {
            ensure!(
                self.writer.as_ref().is_none_or(Writer::deleted),
                "session deletion is not confirmed"
            );
            return Ok((Reply::Ended, true));
        };
        ensure!(!self.frozen(), "session is shutting down");
        if command.is_program_resume() {
            ensure!(source.is_none(), "a pane cannot decide program recovery");
            return self.program_command(guard, id, layout, command);
        }
        if let Some(pane) = source {
            if live.focused_view(pane) != Some(id) {
                return Ok((Reply::Ok, false));
            }
        } else {
            ensure!(
                !command.needs_layout() || layout == Some(live.layout_revision),
                "session layout has changed"
            );
        }
        let before = save::Before::command(live, &command);
        let (reply, ended) = live.apply(id, source, command)?;
        if ended {
            self.finish_close(guard)?;
        } else if let Some(urgent) = before.urgency(live) {
            self.save_layout(guard, urgent)?;
        }
        Ok((reply, ended))
    }

    pub fn poll(
        &self,
        id: u64,
        after: Option<u64>,
        scroll: Option<(u64, WheelScroll)>,
    ) -> Result<Reply> {
        match self.poll_with_cache(id, after, scroll, None, false)? {
            PollOutcome::Snapshot { snapshot, .. } => Ok(Reply::Snapshot(snapshot)),
            PollOutcome::Unchanged { .. } => Ok(Reply::Unchanged),
            PollOutcome::Ended => Ok(Reply::Ended),
        }
    }

    pub fn poll_view(
        &self,
        id: u64,
        after: Option<u64>,
        image_cache: Option<&WireImageMetaCache>,
        cell_deltas: bool,
    ) -> Result<PollOutcome> {
        self.poll_with_cache(id, after, None, image_cache, cell_deltas)
    }

    fn poll_with_cache(
        &self,
        id: u64,
        after: Option<u64>,
        scroll: Option<(u64, WheelScroll)>,
        image_cache: Option<&WireImageMetaCache>,
        cell_deltas: bool,
    ) -> Result<PollOutcome> {
        let (capture, deadline) = {
            let mut guard = self.lock_live();
            let Some(live) = guard.as_mut() else {
                return Ok(PollOutcome::Ended);
            };
            if let Some((layout, scroll)) = scroll {
                live.apply_scroll(id, layout, scroll)?;
            }
            live.capture(id, after)?
        };
        match capture {
            Some(capture) => {
                let (snapshot, sent_assets) = capture.encode(image_cache, after, cell_deltas)?;
                Ok(PollOutcome::Snapshot {
                    snapshot,
                    sent_assets,
                })
            }
            None => Ok(PollOutcome::Unchanged {
                image_deadline: deadline,
            }),
        }
    }
}

impl Live {
    fn watch_shell_events(&mut self, id: u64, filter: ShellEventFilter) -> Result<()> {
        filter.validate()?;
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        view.shell_events
            .retain(|event| filter.accepts(&event.event));
        view.shell_event_filter = filter;
        self.update_watches();
        Ok(())
    }

    fn update_watches(&self) {
        let mut filter = ShellEventFilter::default();
        for view in self.views.values() {
            filter
                .user_vars
                .extend(view.shell_event_filter.user_vars.iter().cloned());
            filter.command_finished |= view.shell_event_filter.command_finished;
        }
        self.launch.watch_shell_events(filter);
    }

    fn collect_shell_events(&mut self) -> Vec<u64> {
        let mut dirty = Vec::new();
        for event in self
            .launch
            .shell_events
            .try_iter()
            .take(SHELL_EVENT_QUEUE_CAPACITY)
        {
            if let Some(id) = self.focused_view(event.pane_id)
                && let Some(view) = self.views.get_mut(&id)
                && view.shell_event_filter.accepts(&event.event)
                && view.shell_events.len() < SHELL_EVENT_QUEUE_CAPACITY
            {
                view.shell_events.push(event);
                if !dirty.contains(&id) {
                    dirty.push(id);
                }
            }
        }
        dirty
    }

    fn wake_all(&self) {
        for view in self.views.values() {
            view.wake.close();
        }
    }

    fn notify_dirty_views(&mut self, dirty_panes: &[PaneId], dirty_shell_views: &[u64]) {
        for (&id, view) in &mut self.views {
            let visible_dirty = self
                .mux
                .visible_in_tab(view.location.tab)
                .iter()
                .any(|placement| dirty_panes.contains(&placement.id));
            let label_changed =
                !visible_dirty && !dirty_shell_views.contains(&id) && !dirty_panes.is_empty() && {
                    let digest = tab_labels_digest(&self.mux, view);
                    let changed = digest != view.tab_summary_digest;
                    view.tab_summary_digest = digest;
                    changed
                };
            if visible_dirty || dirty_shell_views.contains(&id) || label_changed {
                view.changed();
            } else if self.clipboard.has_pending(id) || self.dnd.has_pending(id) {
                view.wake.notify();
            }
        }
    }

    fn apply_scroll(&mut self, id: u64, layout: u64, scroll: WheelScroll) -> Result<()> {
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        if scroll
            .serial
            .is_some_and(|serial| view.scroll_ack.is_some_and(|ack| ack.serial == serial))
        {
            return Ok(());
        }
        let moved = layout == self.layout_revision
            && self.mux.tab_for_pane(scroll.pane) == Some(view.location.tab)
            && self.mux.terminal(scroll.pane).is_some_and(|terminal| {
                terminal.scroll_attachment_for_frame(id, scroll.rows, scroll.shift)
            });
        if let Some(serial) = scroll.serial {
            view.scroll_ack = Some(ScrollAck { serial, moved });
        }
        if moved || scroll.serial.is_some() {
            view.changed();
        }
        Ok(())
    }

    fn update_surfaces(&mut self, dirty: &mut Vec<PaneId>) {
        let select = self.launch.surfaces.update(&self.mux, &self.views, dirty);
        for (id, pane) in select {
            let _ = self.focus_pane(id, pane);
        }
    }

    fn apply(
        &mut self,
        id: u64,
        source: Option<PaneId>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        let location = self
            .views
            .get(&id)
            .context("attachment has ended")?
            .location;
        match command {
            Command::Reload(settings) => self.reload_settings(id, *settings)?,
            Command::Resize { grid, cell_px } => {
                let requested = Geometry::new(grid, cell_px)?;
                self.views
                    .get_mut(&id)
                    .context("attachment has ended")?
                    .preferred = requested;
                if self.size_owner == Some(id) {
                    self.apply_geometry(requested)?;
                }
            }
            Command::History { pane, action } => return self.history(id, pane, action),
            Command::CopyOutput {
                pane,
                col,
                row,
                scroll_offset,
                screen_revision,
            } => {
                ensure!(
                    self.mux.visible_rect_in(location.tab, pane).is_some(),
                    "pane is not visible"
                );
                let output = self.mux.terminal(pane).and_then(|terminal| {
                    terminal.command_output_from_frame(col, row, scroll_offset, screen_revision)
                });
                return Ok((output.map_or(Reply::Ok, Reply::CopiedOutput), false));
            }
            Command::KittyDnd {
                pane,
                input,
                fallback_paths,
            } => self.drop_input(id, location.tab, pane, input, &fallback_paths)?,
            Command::TakeSize => {
                self.apply_geometry(self.views[&id].preferred)?;
                self.size_owner = Some(id);
            }
            Command::PasteClipboard => {
                let pane = source.unwrap_or(location.pane);
                if let Some(terminal) = self.mux.terminal(pane)
                    && self.clipboard.paste(id, pane, terminal)?
                {
                    self.views
                        .get_mut(&id)
                        .context("attachment has ended")?
                        .changed();
                }
            }
            Command::Input {
                pane,
                input,
                follow_selection,
            } => {
                // Requests from one window apply in order, so the view's
                // selection already includes the sender's earlier tab and pane
                // changes. Pointer input stays at the pane it was aimed at.
                let pane = if follow_selection && !matches!(input, Input::Mouse { .. }) {
                    location.pane
                } else {
                    pane
                };
                return self.apply_input(id, pane, input);
            }
            Command::InspectProgram(_)
            | Command::CancelPreparation(_)
            | Command::DecideProgram { .. }
            | Command::UseShell(_) => {
                unreachable!("handled before applying ordinary commands")
            }
            Command::FocusPane(pane) => self.focus_pane(id, pane)?,
            Command::FocusDirection(direction) => {
                if !self.focus_neighbor(id, location.pane, direction)?
                    && let Some(view) = self.views.get(&id)
                {
                    view.wake.notify();
                }
            }
            Command::FocusTab(index) => self.focus_tab(id, index)?,
            Command::RelativeTab(delta) => {
                let index = self
                    .mux
                    .relative_tab_of(location.tab, delta)
                    .context("tab has ended")?;
                self.focus_tab(id, index)?;
            }
            Command::NewTab => {
                self.open(
                    id,
                    location.pane,
                    self.launch.default_command.clone(),
                    None,
                    None,
                    None,
                )?;
            }
            Command::OpenSsh(host) => {
                self.open(id, location.pane, Vec::new(), Some(host), None, None)?
            }
            Command::Split(direction) => {
                let ssh_host = self.mux.ssh_host(location.pane).cloned();
                self.open(
                    id,
                    location.pane,
                    self.launch.default_command.clone(),
                    ssh_host,
                    None,
                    Some(direction),
                )?;
            }
            Command::Open { split, argv, cwd } => {
                self.open(id, location.pane, argv, None, cwd.as_deref(), split)?
            }
            Command::Adjust { direction, cells } => {
                self.adjust_pane(location.pane, direction, cells)?;
            }
            Command::AdjustPane {
                pane,
                direction,
                cells,
            } => {
                if self.mux.drag_divider_and_resize(pane, direction, cells)? {
                    self.layout_changed();
                }
            }
            Command::ClosePane(pane) => {
                let previous_tabs = tab_order(&self.mux);
                let outcome = self.mux.close_pane(pane);
                return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
            }
            Command::CloseTab { pane } => {
                if let Some(tab) = self.mux.tab_for_pane(pane) {
                    let previous_tabs = tab_order(&self.mux);
                    let outcome = self.mux.close_tab(tab);
                    return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
                }
            }
        }
        Ok((Reply::Ok, false))
    }

    fn reload_settings(&mut self, id: u64, settings: crate::session_wire::Reload) -> Result<()> {
        settings.validate()?;
        let crate::session_wire::Reload {
            default_command,
            style,
            palette_changed,
            color,
            kitty_graphics,
            filter,
        } = settings;
        self.watch_shell_events(id, filter)?;
        // Attachment IDs increase monotonically. The oldest remaining
        // local owner controls shared settings, independent of PTY sizing.
        let owner = self
            .views
            .iter()
            .find(|(_, view)| view.access == Access::Owner);
        if !matches!(owner, Some((&owner, _)) if owner == id) {
            return Ok(());
        }
        self.mux.for_each(|terminal| {
            if palette_changed {
                style.apply_palette(terminal);
            }
            style.apply_cursor(terminal);
        });
        self.launch
            .reload(default_command, style, color, kitty_graphics);
        Ok(())
    }

    fn drop_input(
        &mut self,
        id: u64,
        tab: TabId,
        pane: PaneId,
        input: DndInput,
        fallback_paths: &[PathBuf],
    ) -> Result<()> {
        // Pointer requests start transfers and need the pane on screen.
        // Replies of a running transfer follow it across tab changes.
        // A pane that ended or left the screen declines without a notice.
        let pointer = matches!(
            input,
            DndInput::Hover { .. } | DndInput::Drop { .. } | DndInput::Gesture { .. }
        );
        let terminal = self
            .mux
            .terminal(pane)
            .filter(|_| !pointer || self.mux.visible_rect_in(tab, pane).is_some());
        let failure = match input {
            DndInput::Hover { hover, .. } => Some(DndEvent::DropStatus {
                hover,
                status: KittyDropStatus::Reject,
            }),
            DndInput::Drop { transfer, .. } => Some(DndEvent::DropRejected { transfer }),
            _ => None,
        };
        let is_file_drop =
            matches!(input, DndInput::Drop { operations, .. } if operations & 1 != 0);
        match terminal.and_then(|terminal| Some((terminal, terminal.kitty_dnd(id, input).ok()?))) {
            Some((terminal, KittyDropStatus::Disabled))
                if is_file_drop && !fallback_paths.is_empty() =>
            {
                let program = if terminal.modes().alternate_screen {
                    None
                } else {
                    self.mux.program(pane)
                };
                let text = shell_paste_text(fallback_paths, program);
                terminal.clear_selection();
                terminal.paste(&text)?;
            }
            None => {
                if let Some(failure) = failure {
                    self.dnd.push(id, pane, failure);
                    if let Some(view) = self.views.get(&id) {
                        view.wake.notify();
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn apply_input(&mut self, id: u64, pane: PaneId, input: Input) -> Result<(Reply, bool)> {
        // Resolve after all earlier mouse requests, even when the window
        // has not yet received a frame with the updated selection.
        if matches!(&input, Input::Physical { event, .. }
                    if event.legacy_interrupt && event.action == laztty_core::KeyAction::Press)
            && let Some(text) = self
                .mux
                .terminal(pane)
                .and_then(|t| t.attachment_selection(id))
        {
            return Ok((Reply::CopiedOutput(text), false));
        }
        if input::handle(
            &self.mux,
            &mut self.views,
            id,
            pane,
            input,
            self.geometry.cell_px,
        )? {
            self.views
                .get_mut(&id)
                .context("attachment has ended")?
                .changed();
        }
        Ok((Reply::Ok, false))
    }

    fn apply_geometry(&mut self, geometry: Geometry) -> Result<()> {
        if self.geometry != geometry {
            if let Err(error) = self.mux.resize_all(geometry.grid, geometry.cell_px) {
                let _ = self
                    .mux
                    .resize_all(self.geometry.grid, self.geometry.cell_px);
                return Err(error);
            }
            self.geometry = geometry;
            self.layout_changed();
        }
        Ok(())
    }

    fn pane_cwd(&self, pane: PaneId, requested: Option<&str>) -> Result<PathBuf> {
        let directory = self.mux.directory(pane).context("pane has ended")?;
        // A restored directory may have disappeared. Do not reinterpret an
        // explicit path, or change where a live terminal opens a child.
        if requested.is_none()
            && matches!(self.mux.session(pane), Some(PaneSlot::Dormant))
            && !directory.is_dir()
        {
            return Ok(self.launch.directory.clone());
        }
        Ok(resolve_cwd(directory, requested))
    }

    fn open(
        &mut self,
        id: u64,
        source_pane: PaneId,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        requested: Option<&str>,
        split: Option<Direction>,
    ) -> Result<()> {
        let cwd = self.pane_cwd(source_pane, requested)?;
        let split = split.map(|direction| (source_pane, direction));
        if let Some(pane) = self.open_pane(argv, ssh_host, cwd, split)? {
            let tab = self.mux.tab_for_pane(pane).expect("created pane has a tab");
            self.remember(id, Location { tab, pane })?;
            self.layout_changed();
        }
        Ok(())
    }

    fn open_pane(
        &mut self,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        cwd: PathBuf,
        split: Option<(PaneId, Direction)>,
    ) -> Result<Option<PaneId>> {
        let grid = if let Some((target, direction)) = split {
            let Some(grid) = self.mux.split_size_for(target, direction) else {
                return Ok(None);
            };
            grid
        } else {
            self.geometry.grid
        };
        let reservation = self.mux.reserve_pane();
        let pane_id = reservation.id();
        let (terminal, program, source) =
            self.launch
                .start(pane_id, argv, ssh_host, &cwd, self.geometry.pane(grid))?;
        if let Some((target, _)) = split {
            ensure!(
                self.mux.session(target).is_some_and(PaneSlot::available),
                "split parent has exited"
            );
        }
        let placed = self
            .mux
            .place_pane_at(
                reservation,
                PaneSlot::Running(Box::new(terminal)),
                cwd,
                program,
                split,
            )
            .context("split parent has ended")?;
        debug_assert_eq!(placed, pane_id);
        if let Err(error) = self
            .mux
            .resize_all(self.geometry.grid, self.geometry.cell_px)
        {
            drop(self.mux.close_pane(pane_id));
            let _ = self
                .mux
                .resize_all(self.geometry.grid, self.geometry.cell_px);
            return Err(error);
        }
        source.bind(pane_id, &mut self.launch.surfaces);
        Ok(Some(pane_id))
    }

    fn focus_pane(&mut self, id: u64, pane: PaneId) -> Result<()> {
        let tab = self.mux.tab_for_pane(pane).context("pane has ended")?;
        if let Some(recovery) = &mut self.recovery {
            recovery.select(pane);
        }
        self.remember(id, Location { tab, pane })
    }

    fn focus_neighbor(&mut self, id: u64, source: PaneId, direction: Direction) -> Result<bool> {
        let Some(pane) = self
            .mux
            .neighbor_of(source, direction)
            .filter(|&pane| self.mux.session(pane).is_some_and(PaneSlot::available))
        else {
            return Ok(false);
        };
        let Some(tab) = self.mux.tab_for_pane(pane) else {
            return Ok(false);
        };
        self.remember(id, Location { tab, pane })?;
        Ok(true)
    }

    fn adjust_pane(&mut self, pane_id: PaneId, direction: Direction, cells: i32) -> Result<bool> {
        let resized = self.mux.adjust_pane_and_resize(pane_id, direction, cells)?;
        if resized {
            self.layout_changed();
        }
        Ok(resized)
    }

    fn finish_removal(&mut self, outcome: EndOutcome<PaneSlot>, previous_tabs: &[TabId]) -> bool {
        for &pane in outcome.panes() {
            self.dnd.end_pane(pane);
            self.launch.surfaces.remove(pane);
            self.launch.resume_policy().forget(pane);
            self.programs.jobs.remove(&pane);
            self.forget_pending(pane);
        }
        if outcome.last_pane().is_some() {
            return true;
        }
        if !outcome.panes().is_empty() {
            for (&id, view) in &mut self.views {
                view.repair(&self.mux, previous_tabs);
                self.clipboard.select(id, view.location.pane);
            }
            let ids: Vec<_> = self.views.keys().copied().collect();
            for id in ids {
                input::align_focus(&self.mux, &mut self.views, id);
            }
            if self.mux.session(self.last.pane).is_none() {
                let index = fallback_index(&self.mux, self.last, previous_tabs);
                let tab = self
                    .mux
                    .tab_at(index)
                    .expect("live mux has a surviving tab");
                let pane = self
                    .mux
                    .tab_active_pane(tab)
                    .expect("surviving tab has a pane");
                self.last = Location { tab, pane };
            }
            if let Err(error) = self
                .mux
                .resize_all(self.geometry.grid, self.geometry.cell_px)
            {
                tracing::warn!("resize surviving session panes: {error:#}");
            }
            self.layout_changed();
            self.request_visible();
        }
        false
    }

    fn focus_tab(&mut self, id: u64, index: usize) -> Result<()> {
        let tab = self.mux.tab_at(index).context("tab has ended")?;
        let pane = self.views[&id].pane_for(&self.mux, index, tab);
        self.remember(id, Location { tab, pane })
    }

    fn remember(&mut self, id: u64, location: Location) -> Result<()> {
        self.mux.set_tab_active(location.pane);
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        let previous = view.location.pane;
        view.select(location);
        if previous != view.location.pane {
            view.input.release_buttons(&self.mux);
            self.launch.surfaces.release_focus(id, previous);
            self.programs.dismiss(id);
        }
        self.last = view.location;
        self.launch.notify_ready();
        self.clipboard.select(id, view.location.pane);
        view.changed();
        input::align_focus(&self.mux, &mut self.views, id);
        self.request_visible();
        Ok(())
    }

    fn changed(&mut self) {
        for view in self.views.values_mut() {
            view.changed();
        }
    }

    fn layout_changed(&mut self) {
        self.launch.notify_ready();
        for view in self.views.values_mut() {
            view.input.release_buttons(&self.mux);
        }
        self.programs.invalidate();
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.changed();
    }

    fn capture(
        &mut self,
        id: u64,
        after: Option<u64>,
    ) -> Result<(Option<Capture>, Option<Instant>)> {
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        if let Some(window) = &mut view.window {
            window.pending = false;
        }
        if after == Some(view.revision) {
            if view.image_deadline.is_none_or(|time| time > Instant::now()) {
                return Ok((None, view.image_deadline));
            }
            view.changed();
        }
        let tab = self
            .mux
            .tab_index_of(view.location.tab)
            .context("attachment tab has ended")?;
        // Keep the established wire cell limit even for very large grids.
        let mut overscan_budget =
            MAX_FRAME_CELLS - usize::from(self.geometry.grid.0) * usize::from(self.geometry.grid.1);
        let mut panes = Vec::new();
        let mut dormant = Vec::new();
        for placement in self.mux.visible_in(tab) {
            let Some(terminal) = self.mux.terminal(placement.id) else {
                let rect = placement.rect;
                dormant.push(DormantPane {
                    id: placement.id,
                    state: self
                        .recovery
                        .as_ref()
                        .map(|r| r.state_for_view(placement.id, id))
                        .unwrap_or_default(),
                    rect: [rect.x, rect.y, rect.w, rect.h],
                });
                continue;
            };
            let (frame, history) = view.history.frame(
                terminal,
                id,
                placement.id,
                usize::from(placement.rect.w) <= overscan_budget,
            );
            if let Some(preceding) = &frame.preceding {
                overscan_budget = overscan_budget.saturating_sub(preceding.cells.len());
            }
            panes.push((placement, frame, history));
        }
        let surfaces = self
            .launch
            .surfaces
            .snapshot(id, &mut panes, view.preferred.cell_px);
        let cells: usize = panes.iter().map(|(_, frame, _)| frame.cells.len()).sum();
        ensure!(
            cells <= MAX_FRAME_CELLS,
            "session snapshot exceeds the cell limit"
        );
        let mut labels = tab_summaries(&self.mux, tab, view);
        sync_active_tab_label(
            &mut labels,
            tab,
            view.pane_for(&self.mux, tab, view.location.tab),
            &panes,
        );
        view.tab_summary_digest = hash_tab_labels(&labels);
        view.image_deadline = panes
            .iter()
            .filter_map(|(_, frame, _)| frame.next_image_frame)
            .min();
        Ok((
            Some(Capture {
                encoded_cells: view.encoded_cells.clone(),
                revision: view.revision,
                layout_revision: self.layout_revision,
                grid: self.geometry.grid,
                active: view.location.pane,
                tab,
                tabs: self.mux.tab_count(),
                labels,
                panes,
                dormant,
                scroll_ack: view.scroll_ack,
                shell_events: std::mem::take(&mut view.shell_events),
                surfaces,
            }),
            None,
        ))
    }
}

fn tab_summaries(mux: &SessionMux, active_tab: usize, view: &View) -> Vec<TabSummary> {
    mux.tab_info_for(active_tab, |index, id| view.pane_for(mux, index, id))
        .map(TabSummary::from)
        .collect()
}

/// Keep the active tab's summary consistent with the frame already captured for
/// its active pane so concurrent PTY updates cannot produce a torn snapshot
/// where `frame.progress` and `labels[tab].progress` disagree.
fn sync_active_tab_label(
    labels: &mut [TabSummary],
    tab: usize,
    label_pane: PaneId,
    panes: &[(PanePlacement, Frame, FrameHistory)],
) {
    let Some(label) = labels.get_mut(tab) else {
        return;
    };
    let Some((_, frame, _)) = panes
        .iter()
        .find(|(placement, _, _)| placement.id == label_pane)
    else {
        return;
    };
    label.progress = frame.progress;
    if let Some(directory) = &frame.directory {
        label.directory = directory.to_string();
    }
}

fn tab_labels_digest(mux: &SessionMux, view: &View) -> u64 {
    hash_tab_labels(&tab_summaries(mux, 0, view))
}

fn hash_tab_labels(labels: &[TabSummary]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for tab in labels {
        tab.directory.hash(&mut hasher);
        tab.program.hash(&mut hasher);
        tab.program_status.hash(&mut hasher);
        tab.progress
            .map(|p| (p.state as u8, p.percent))
            .hash(&mut hasher);
        tab.ssh_host.hash(&mut hasher);
    }
    hasher.finish()
}

fn resolve_cwd(directory: PathBuf, requested: Option<&str>) -> PathBuf {
    match requested {
        Some(path) => directory.join(path),
        None => directory,
    }
}

struct Capture {
    encoded_cells: EncodedPaneCells,
    revision: u64,
    layout_revision: u64,
    grid: (u16, u16),
    active: PaneId,
    tab: usize,
    tabs: usize,
    labels: Vec<TabSummary>,
    panes: Vec<(PanePlacement, Frame, FrameHistory)>,
    dormant: Vec<DormantPane>,
    scroll_ack: Option<ScrollAck>,
    shell_events: Vec<PaneEvent>,
    surfaces: Vec<crate::session_wire::Surface>,
}

impl Capture {
    fn encode(
        mut self,
        image_cache: Option<&WireImageMetaCache>,
        after: Option<u64>,
        cell_deltas: bool,
    ) -> Result<(Snapshot, Vec<WireImageSent>)> {
        // This lock belongs to this attachment's encoding cache. The live
        // session lock is already released and other attachments can encode.
        let mut cache = lock_or_recover(&self.encoded_cells);
        let epoch = CellEpoch {
            revision: self.revision,
            layout: self.layout_revision,
            tab: self.tab,
            grid: self.grid,
        };
        let base = after.filter(|revision| {
            cell_deltas
                && cache.epoch
                    == Some(CellEpoch {
                        revision: *revision,
                        ..epoch
                    })
        });
        let dormant = &self.dormant;
        let encode = |frames: &[(PanePlacement, Frame, FrameHistory)]| {
            encode_panes(frames, dormant, &cache.panes, image_cache, base)
        };
        let (mut panes, sent_assets) = encode(&self.panes).or_else(|error| {
            // Keep the viewport available when its optional preceding rows
            // take a valid snapshot past the wire limits.
            let mut trimmed = false;
            for (_, frame, _) in &mut self.panes {
                trimmed |= frame.omit_preceding();
            }
            if trimmed {
                encode(&self.panes)
            } else {
                Err(error)
            }
        })?;
        let mut previous = std::mem::take(&mut cache.panes);
        let mut remaining = CELL_CACHE_BYTES;
        cache.panes = panes
            .iter_mut()
            .zip(self.panes)
            .filter_map(|(pane, (_, frame, _))| {
                let cells = pane.frame.cache_encoded_cells(
                    frame,
                    previous.remove(&pane.id),
                    &mut remaining,
                )?;
                pane.frame.cache_cells = cell_deltas;
                Some((pane.id, cells))
            })
            .collect();
        cache.epoch = cell_deltas.then_some(epoch);
        Ok((
            Snapshot {
                revision: self.revision,
                layout_revision: self.layout_revision,
                grid: self.grid,
                active: self.active,
                tab: self.tab,
                tabs: self.tabs,
                labels: self.labels,
                panes,
                dormant: self.dormant,
                scroll_ack: self.scroll_ack,
                shell_events: self.shell_events,
                surfaces: self.surfaces,
            },
            sent_assets,
        ))
    }
}

fn encode_panes(
    panes: &[(PanePlacement, Frame, FrameHistory)],
    dormant: &[DormantPane],
    cache: &BTreeMap<PaneId, EncodedCells>,
    image_cache: Option<&WireImageMetaCache>,
    base: Option<u64>,
) -> Result<(Vec<PaneFrame>, Vec<WireImageSent>)> {
    let mut remaining_images = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut sent_assets = Vec::new();
    let panes: Vec<_> = panes
        .iter()
        .map(|(pane, frame, history)| {
            let rect = pane.rect;
            Ok(PaneFrame {
                id: pane.id,
                rect: [rect.x, rect.y, rect.w, rect.h],
                frame: WireFrame::encode_for_view(
                    frame,
                    &mut remaining_images,
                    cache.get(&pane.id),
                    image_cache,
                    &mut sent_assets,
                    base,
                )?,
                history_rows: history.rows,
                screen_revision: history.screen_revision,
            })
        })
        .collect::<Result<_>>()?;
    ensure!(
        crate::session_wire::fits_cell_limit(&panes, dormant),
        "session snapshot exceeds the cell limit"
    );
    let text: usize = panes.iter().map(|pane| pane.frame.text_byte_count()).sum();
    ensure!(
        text <= MAX_FRAME_TEXT_BYTES,
        "session snapshot exceeds the text limit"
    );
    Ok((panes, sent_assets))
}

fn lock_live_or_close<'a, T>(
    mutex: &'a Mutex<Option<T>>,
    session_id: &str,
    on_close: impl FnOnce(T),
) -> MutexGuard<'a, Option<T>> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            if let Some(live) = guard.take() {
                tracing::error!(
                    session = %session_id,
                    "session live state mutex was poisoned; closing session"
                );
                on_close(live);
            }
            mutex.clear_poison();
            guard
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_core::{ProgressState, TerminalProgress};
    use laztty_session::PaneRect;
    use std::sync::Arc;

    fn tab_summary(directory: &str, progress: Option<TerminalProgress>) -> TabSummary {
        TabSummary {
            directory: directory.into(),
            program: "pwsh".into(),
            program_status: None,
            progress,
            ssh_host: None,
        }
    }

    fn pane_entry(id: PaneId, frame: Frame) -> (PanePlacement, Frame, FrameHistory) {
        (
            PanePlacement {
                id,
                rect: PaneRect {
                    x: 0,
                    y: 0,
                    w: frame.cols,
                    h: frame.rows,
                },
            },
            frame,
            FrameHistory {
                rows: 0,
                screen_revision: Some(1),
            },
        )
    }

    #[test]
    fn dormant_cells_consume_the_same_budget_as_the_optional_preceding_row() {
        let frame = crate::session_frame::tests::frame();
        assert!(frame.preceding.is_some());
        let capture = Capture {
            encoded_cells: Default::default(),
            revision: 1,
            layout_revision: 1,
            grid: (1000, 1000),
            active: 1,
            tab: 0,
            tabs: 1,
            labels: vec![tab_summary("/", None)],
            panes: vec![pane_entry(1, frame)],
            // Exactly a million cells with the visible 3 by 2 terminal.
            dormant: vec![
                DormantPane {
                    state: Default::default(),
                    id: 2,
                    rect: [3, 0, 997, 2],
                },
                DormantPane {
                    state: Default::default(),
                    id: 3,
                    rect: [0, 2, 1000, 998],
                },
            ],
            scroll_ack: None,
            shell_events: Vec::new(),
            surfaces: Vec::new(),
        };
        let (snapshot, _) = capture.encode(None, None, false).unwrap();
        assert_eq!(snapshot.panes[0].frame.cell_count(), 6);
        assert!(crate::session_wire::fits_cell_limit(
            &snapshot.panes,
            &snapshot.dormant
        ));
    }

    #[test]
    fn cell_deltas_require_the_acknowledged_snapshot_and_matching_layout() {
        let cache = EncodedPaneCells::default();
        let frame = crate::session_frame::test_frame();
        let capture = |revision, layout_revision, tab| Capture {
            encoded_cells: cache.clone(),
            revision,
            layout_revision,
            grid: (3, 2),
            active: 1,
            tab,
            tabs: 2,
            labels: vec![tab_summary("/", None), tab_summary("/other", None)],
            panes: vec![pane_entry(1, frame.clone())],
            dormant: vec![],
            scroll_ack: None,
            shell_events: vec![],
            surfaces: vec![],
        };

        for (revision, after, layout, tab, offer_deltas, expected) in [
            (5, None, 1, 0, true, None),
            (6, Some(4), 1, 0, true, None),
            (7, Some(6), 1, 0, true, Some(6)),
            (8, Some(7), 2, 0, true, None),
            (9, Some(8), 2, 1, true, None),
            (10, Some(9), 2, 1, false, None),
            (11, Some(10), 2, 1, true, None),
            (12, Some(11), 2, 1, true, Some(11)),
        ] {
            let (snapshot, _) = capture(revision, layout, tab)
                .encode(None, after, offer_deltas)
                .unwrap();
            let value = serde_json::to_value(&snapshot.panes[0].frame).unwrap();
            assert_eq!(
                value["cell_delta"]["base"].as_u64(),
                expected,
                "revision {revision}"
            );
            assert_eq!(snapshot.panes[0].frame.cache_cells, offer_deltas);
        }
    }

    #[test]
    fn sync_active_tab_label_matches_captured_pane_frame() {
        let stale = Some(TerminalProgress {
            state: ProgressState::Normal,
            percent: Some(42),
        });
        let other = Some(TerminalProgress {
            state: ProgressState::Paused,
            percent: Some(75),
        });
        let mut labels = vec![tab_summary("/other", other), tab_summary("/stale", stale)];

        let mut cleared_frame = crate::session_frame::tests::frame();
        cleared_frame.progress = None;
        cleared_frame.directory = Some(Arc::from("/updated"));

        let panes = vec![pane_entry(7, cleared_frame)];
        sync_active_tab_label(&mut labels, 1, 7, &panes);

        assert_eq!(labels[0].progress, other);
        assert_eq!(labels[0].directory, "/other");
        assert_eq!(labels[1].progress, None);
        assert_eq!(labels[1].directory, "/updated");
    }

    #[test]
    fn lock_live_or_close_ends_session_and_wakes_views_on_poison() {
        let wake = Arc::new(ViewWake::default());
        let before = wake.seq();
        let live = Arc::new(Mutex::new(Some(Arc::clone(&wake))));
        let poisoned = Arc::clone(&live);
        let handle = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("simulated panic inside Live::apply");
        });
        assert!(handle.join().is_err());
        assert!(live.is_poisoned());

        let mut closed = false;
        {
            let guard = lock_live_or_close(&live, "test-session", |view_wake| {
                closed = true;
                view_wake.close();
            });
            assert!(guard.is_none());
        }
        assert!(closed);
        assert!(wake.is_closed());
        assert_ne!(wake.seq(), before);
        assert!(!live.is_poisoned());
        assert!(lock_live_or_close(&live, "test-session", |_| unreachable!()).is_none());
    }
}
