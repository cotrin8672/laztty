use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use laztty_terminal_api::{ShellEvent, UserVars};
use rune_psychoscript::{Data, ErrorKind, JsFn, Script, ScriptError, ScriptOptions, Sources, Val};

use super::{Action, Config, KeyMap, keymap::Binding, script::api::State};
use crate::session_wire::{PaneEvent, ProgramPrompt, ShellEventFilter};

mod api;
mod budget;
mod elements;
mod exec;
mod keys;
pub(super) mod load;
mod options;
mod state;
mod theme;

pub(crate) use state::{ScriptPane, ScriptProgress, ScriptTab, ScriptView};

const DEFAULT_TIME_LIMIT_MS: u32 = 10;
const LOADING_RETRY_TIME_LIMIT_MS: u32 = 500;
const MAX_REBUILD_FAILURES: u8 = 3;
const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 256;

pub(crate) enum KeyResult {
    Action(Action),
    Pass,
    Consumed,
}

#[derive(Default, Clone)]
pub(crate) struct ShellHandlers(Option<Rc<RefCell<Runtime>>>);

struct Runtime {
    sources: Sources,
    loaded: Loaded,
    needs_rebuild: bool,
    rebuild_failures: u8,
    resume_taken: bool,
    started: Instant,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    clock: budget::Clock,
}

struct Loaded {
    state: Rc<RefCell<State>>,
    script: Script,
    /// `script.timeLimit` or its default: the limit each call is meant to have.
    time_limit: Duration,
    resume_callback: Option<JsFn>,
    sidebar_render: Option<JsFn>,
    open_link: Option<JsFn>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        if let Ok(state) = self.state.try_borrow() {
            state.exec.close();
        }
    }
}

pub(crate) struct PollOutcome {
    pub actions: Vec<Action>,
    /// The pane `actions` act on when they do not name one: the pane of the
    /// shell event whose handler was awaiting, or `None` for the active pane.
    pub source_pane: Option<u64>,
    pub entered: bool,
    pub error: Option<anyhow::Error>,
}

pub(crate) struct SidebarRenderOutcome {
    pub el: Option<laztty_render::El>,
    pub error: Option<String>,
    pub fatal: bool,
    pub scroll: Option<String>,
}

/// What a `shell.resume` function chose for one candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumeChoice {
    /// Show the review (also for errors, timeouts and any other value).
    Ask,
    /// Open the normal shell and discard the candidate.
    Skip,
    /// Resume without the review. The server runs it only after the same
    /// checks as `resume: "auto"`; otherwise the window shows the review.
    Auto,
}

/// Lives only in the window opened by `session recover`, not in a session or its wire format.
pub(crate) struct ResumeReview {
    runtime: Rc<RefCell<Runtime>>,
    panes: BTreeMap<u64, bool>,
}

pub(crate) struct DispatchOutcome {
    pub actions: Vec<Action>,
    pub error: Option<anyhow::Error>,
    pub async_pending: bool,
}

pub(crate) struct CallGuard {
    state: Rc<RefCell<State>>,
}

impl CallGuard {
    fn new(state: &Rc<RefCell<State>>) -> Self {
        state.borrow_mut().begin_callback();
        Self {
            state: Rc::clone(state),
        }
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.end_callback();
        }
    }
}

fn script_error(error: ScriptError) -> anyhow::Error {
    if error.kind == ErrorKind::Timeout && !error.message.contains("timed out") {
        anyhow!("timed out: {}", error.message)
    } else {
        anyhow!(error.message)
    }
}

fn is_fatal(error: &ScriptError) -> bool {
    matches!(error.kind, ErrorKind::Timeout | ErrorKind::Memory)
}

/// The pane that actions run by a poll act on. `run` cannot tell which
/// awaiting handler called it, so while handlers from one pane are awaiting,
/// the poll's actions go to that pane (a timer's action in the same poll
/// goes there too). With handlers from several panes awaiting, the actions
/// are dropped rather than sent to a pane that may not be theirs.
fn poll_source_pane(
    origins: &BTreeSet<u64>,
    actions: &mut Vec<Action>,
) -> (Option<u64>, Option<anyhow::Error>) {
    let mut panes = origins.iter().copied();
    match (panes.next(), panes.next()) {
        (None, _) => (None, None),
        (Some(pane), None) => (Some(pane), None),
        (Some(_), Some(_)) if actions.is_empty() => (None, None),
        (Some(_), Some(_)) => {
            actions.clear();
            (
                None,
                Some(anyhow!(
                    "TypeScript actions were skipped: event handlers from several panes were awaiting, so their pane is unknown"
                )),
            )
        }
    }
}

fn deadline_from(started: Instant, seconds: f64) -> Option<Instant> {
    if !seconds.is_finite() {
        return None;
    }
    let duration = Duration::try_from_secs_f64(seconds.max(0.0)).ok()?;
    started.checked_add(duration)
}

impl Runtime {
    fn rebuild(&mut self) -> Result<()> {
        if self
            .loaded
            .state
            .try_borrow_mut()
            .is_ok_and(|mut state| state.take_overran())
        {
            self.needs_rebuild = true;
        }
        if !self.needs_rebuild {
            return Ok(());
        }
        if self.rebuild_failures >= MAX_REBUILD_FAILURES {
            anyhow::bail!(
                "TypeScript configuration rebuild failed {MAX_REBUILD_FAILURES} times; save the configuration to retry"
            );
        }
        if let Ok(state) = self.loaded.state.try_borrow() {
            state.exec.close();
        }
        let view = self.loaded.state.borrow().view.clone();
        let (loaded, _) =
            build_loaded(self.sources.clone(), self.waker.clone()).inspect_err(|_| {
                self.rebuild_failures = self.rebuild_failures.saturating_add(1);
            })?;
        loaded.state.borrow_mut().view = view;
        self.loaded = loaded;
        self.started = Instant::now();
        self.needs_rebuild = false;
        self.rebuild_failures = 0;
        Ok(())
    }

    fn recover_after_failure(&mut self) {
        self.needs_rebuild = true;
        self.rebuild_failures = 0;
    }

    pub(crate) fn close_exec(&self) {
        if let Ok(state) = self.loaded.state.try_borrow() {
            state.exec.close();
        }
    }

    fn set_view(&mut self, view: ScriptView) {
        self.loaded.state.borrow_mut().view = view;
    }

    fn set_waker(&mut self, waker: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Some(waker) = &waker {
            self.loaded.script.set_waker(waker.clone());
        }
        self.waker = waker;
    }

    fn deadline(&self) -> Option<Instant> {
        if self.needs_rebuild {
            return None;
        }
        let deadline = self.loaded.script.next_deadline()?;
        deadline_from(self.started, deadline)
    }

    fn poll(&mut self, now: Instant) -> PollOutcome {
        if let Err(error) = self.rebuild() {
            return PollOutcome {
                actions: Vec::new(),
                source_pane: None,
                entered: false,
                error: Some(error.context("rebuild TypeScript configuration")),
            };
        }
        let now_secs = now.saturating_duration_since(self.started).as_secs_f64();
        let mut tx = Default::default();
        // A handler that finishes in this poll is gone afterwards, but its
        // last `run` calls happened during the poll, so look before it.
        let origins = self.loaded.state.borrow().async_origins.panes();
        let entered = {
            let _guard = CallGuard::new(&self.loaded.state);
            self.loaded.script.poll(now_secs, &mut tx)
        };
        let mut actions = self.loaded.state.borrow_mut().take_pending_actions();
        let (source_pane, origin_error) = poll_source_pane(&origins, &mut actions);
        let fatal = self
            .loaded
            .script
            .with_session(|session| session.is_fatal())
            .unwrap_or(false);
        if fatal {
            self.needs_rebuild = true;
            self.loaded.state.borrow_mut().exec.close();
            return PollOutcome {
                actions,
                source_pane,
                entered: true,
                error: Some(anyhow!(
                    "TypeScript timer callback stopped by the time or memory limit"
                )),
            };
        }
        let entered = entered || !actions.is_empty() || origin_error.is_some();
        PollOutcome {
            actions,
            source_pane,
            entered,
            error: origin_error,
        }
    }

    fn sidebar_render(&self) -> Option<JsFn> {
        self.loaded.sidebar_render.clone()
    }

    fn pane_data(&self, pane_id: u64, user_vars: &UserVars) -> Data {
        let state = self.loaded.state.borrow();
        let mut pane = state
            .view
            .active_pane()
            .filter(|pane| pane.id == pane_id)
            .cloned()
            .unwrap_or_else(|| {
                ScriptPane::fallback(
                    pane_id,
                    user_vars.iter().map(|(k, v)| (k.clone(), v.clone())),
                )
            });
        pane.user_vars = user_vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        state::pane_data(&pane)
    }

    fn pending_actions(&self) -> Vec<Action> {
        self.loaded.state.borrow_mut().take_pending_actions()
    }

    fn registration_active(&self, id: u64) -> bool {
        let state = self.loaded.state.borrow();
        state
            .events
            .user_var_changed
            .iter()
            .chain(state.events.command_finished.iter())
            .chain(state.events.tabs_changed.iter())
            .chain(state.events.focus_changed.iter())
            .any(|registration| registration.id == id)
    }

    fn key(
        &self,
        index: usize,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> std::result::Result<KeyResult, ScriptError> {
        let func = {
            let state = self.loaded.state.borrow();
            state.key_callbacks.get(index).cloned().ok_or_else(|| {
                ScriptError::new(ErrorKind::Missing, "unknown TypeScript key function")
            })?
        };
        i64::try_from(pane_id).map_err(|_| {
            ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range")
        })?;
        let mut event = BTreeMap::new();
        event.insert("pane".into(), self.pane_data(pane_id, user_vars));
        let data = Data::Map(event);
        let guard = CallGuard::new(&self.loaded.state);
        let value = match call_js(&self.loaded.script, &func, &data, false) {
            Ok((value, _)) => value,
            Err(error) => {
                drop(guard);
                return Err(error);
            }
        };
        let result = decode_key_result(&self.loaded.state, value);
        drop(guard);
        result
    }

    fn dispatch(
        &self,
        event: &PaneEvent,
        user_vars: &UserVars,
    ) -> std::result::Result<(Vec<Action>, bool), (Vec<Action>, ScriptError)> {
        i64::try_from(event.pane_id).map_err(|_| {
            (
                Vec::new(),
                ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range"),
            )
        })?;
        let pane = self.pane_data(event.pane_id, user_vars);
        let (registrations, data) = match &event.event {
            // The window shows these itself; scripts do not subscribe to them.
            ShellEvent::DesktopNotification { .. } => return Ok((Vec::new(), false)),
            ShellEvent::UserVarSet { name, value } => {
                let state = self.loaded.state.borrow();
                let registrations: Vec<(u64, JsFn)> = state
                    .events
                    .user_var_changed
                    .iter()
                    .map(|registration| (registration.id, registration.func.clone()))
                    .collect();
                let mut event_map = BTreeMap::new();
                event_map.insert("pane".into(), pane);
                event_map.insert("name".into(), Data::String(name.clone()));
                event_map.insert("value".into(), Data::String(value.clone()));
                (registrations, Data::Map(event_map))
            }
            ShellEvent::CommandFinished { exit_code } => {
                let state = self.loaded.state.borrow();
                let registrations: Vec<(u64, JsFn)> = state
                    .events
                    .command_finished
                    .iter()
                    .map(|registration| (registration.id, registration.func.clone()))
                    .collect();
                let mut event_map = BTreeMap::new();
                event_map.insert("pane".into(), pane);
                event_map.insert("exitCode".into(), Data::Integer(i64::from(*exit_code)));
                (registrations, Data::Map(event_map))
            }
        };
        self.dispatch_registrations(registrations, &data, Some(event.pane_id))
    }

    /// `origin` is the pane a shell event came from; an awaiting handler
    /// keeps it until its promise settles, so later `run` calls reach it.
    fn dispatch_registrations(
        &self,
        registrations: Vec<(u64, JsFn)>,
        data: &Data,
        origin: Option<u64>,
    ) -> std::result::Result<(Vec<Action>, bool), (Vec<Action>, ScriptError)> {
        let mut actions = Vec::new();
        let mut async_pending = false;
        let budget = budget::EventBudget::start(self.loaded.time_limit, self.clock);
        for (id, func) in registrations {
            if !self.registration_active(id) {
                continue;
            }
            if let Err(error) = budget.check() {
                return Err((actions, error));
            }
            let guard = CallGuard::new(&self.loaded.state);
            let origin = origin.map(|pane| (&self.loaded.state, pane));
            let (value, promise) = match call_js_from(&self.loaded.script, &func, data, origin) {
                Ok(result) => result,
                Err(error) => {
                    drop(guard);
                    actions.extend(self.pending_actions());
                    return Err((actions, error));
                }
            };
            async_pending |= promise;
            actions.extend(self.pending_actions());
            let decoded = decode_event_result(&self.loaded.state, value);
            drop(guard);
            match decoded {
                Ok(Some(action)) => actions.push(action),
                Ok(None) => {}
                Err(error) => return Err((actions, error)),
            }
        }
        Ok((actions, async_pending))
    }

    fn dispatch_tabs_changed(
        &self,
    ) -> std::result::Result<(Vec<Action>, bool), (Vec<Action>, ScriptError)> {
        let registrations = {
            let state = self.loaded.state.borrow();
            state
                .events
                .tabs_changed
                .iter()
                .map(|registration| (registration.id, registration.func.clone()))
                .collect::<Vec<_>>()
        };
        let tabs = self.loaded.state.borrow().view.tabs.clone();
        let mut actions = Vec::new();
        let mut async_pending = false;
        let budget = budget::EventBudget::start(self.loaded.time_limit, self.clock);
        for (id, func) in registrations {
            if !self.registration_active(id) {
                continue;
            }
            if let Err(error) = budget.check() {
                return Err((actions, error));
            }
            let guard = CallGuard::new(&self.loaded.state);
            let state_ref = Rc::clone(&self.loaded.state);
            let value = self.loaded.script.eval_fn_with(
                &func,
                |ctx| {
                    let event = ctx.new_object(1);
                    let array = ctx.new_array(tabs.len());
                    for tab in &tabs {
                        let object = api::tab_object(ctx, &state_ref, tab);
                        ctx.array_push(array, object);
                    }
                    ctx.obj_set_str(event, "tabs", array);
                    [event]
                },
                |ctx, value| read_callback_result(ctx, value, true),
            );
            let (value, promise) = match value {
                Ok(Ok(result)) => result,
                Ok(Err(message)) => {
                    drop(guard);
                    actions.extend(self.pending_actions());
                    return Err((actions, ScriptError::new(ErrorKind::Runtime, message)));
                }
                Err(error) => {
                    drop(guard);
                    actions.extend(self.pending_actions());
                    return Err((actions, error));
                }
            };
            async_pending |= promise;
            actions.extend(self.pending_actions());
            let decoded = decode_event_result(&self.loaded.state, value);
            drop(guard);
            match decoded {
                Ok(Some(action)) => actions.push(action),
                Ok(None) => {}
                Err(error) => return Err((actions, error)),
            }
        }
        Ok((actions, async_pending))
    }

    fn open_link(
        &self,
        url: &str,
        path: Option<&str>,
        pane: u64,
    ) -> std::result::Result<bool, ScriptError> {
        let Some(func) = self.loaded.open_link.clone() else {
            return Ok(true);
        };
        let pane = i64::try_from(pane).map_err(|_| {
            ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range")
        })?;
        let mut event = BTreeMap::from([
            ("url".into(), Data::String(url.into())),
            ("paneId".into(), Data::Integer(pane)),
        ]);
        if let Some(path) = path {
            event.insert("path".into(), Data::String(path.into()));
        }
        let _guard = CallGuard::new(&self.loaded.state);
        let (value, _) = call_js(&self.loaded.script, &func, &Data::Map(event), false)?;
        match value {
            Data::String(value) if value == "default" => Ok(true),
            Data::String(value) if value == "handled" => Ok(false),
            Data::Nil => Ok(false),
            _ => Err(ScriptError::new(
                ErrorKind::Runtime,
                "openLink must return 'default', 'handled', or undefined",
            )),
        }
    }

    fn resume(&self, data: &Data) -> std::result::Result<ResumeChoice, ScriptError> {
        let Some(func) = self.loaded.resume_callback.clone() else {
            return Ok(ResumeChoice::Ask);
        };
        let guard = CallGuard::new(&self.loaded.state);
        let (value, _) = call_js(&self.loaded.script, &func, data, false)?;
        drop(guard);
        Ok(match value {
            Data::String(text) if text == "skip" => ResumeChoice::Skip,
            Data::String(text) if text == "auto" => ResumeChoice::Auto,
            _ => ResumeChoice::Ask,
        })
    }
}

impl ShellHandlers {
    fn new(runtime: Runtime) -> Self {
        Self(Some(Rc::new(RefCell::new(runtime))))
    }

    pub(crate) fn open_link(&self, url: &str, path: Option<&str>, pane: u64) -> Result<bool> {
        let Some(runtime) = &self.0 else {
            return Ok(true);
        };
        runtime.borrow_mut().rebuild()?;
        let result = runtime.borrow().open_link(url, path, pane);
        result.map_err(|error| {
            if is_fatal(&error) {
                runtime.borrow_mut().recover_after_failure();
            }
            script_error(error)
        })
    }

    pub(crate) fn take_resume_review(&mut self) -> Option<ResumeReview> {
        let runtime = self.0.as_ref()?.clone();
        let available = {
            let runtime = runtime.borrow();
            !runtime.resume_taken && runtime.loaded.resume_callback.is_some()
        };
        if !available {
            return None;
        }
        runtime.borrow_mut().resume_taken = true;
        Some(ResumeReview {
            runtime,
            panes: BTreeMap::new(),
        })
    }

    pub(crate) fn filter(&self) -> ShellEventFilter {
        let Some(runtime) = &self.0 else {
            return ShellEventFilter::default();
        };
        let runtime = runtime.borrow();
        let state = runtime.loaded.state.borrow();
        ShellEventFilter {
            desktop_notifications: false,
            user_vars: if state.events.user_var_changed.is_empty() {
                BTreeSet::new()
            } else {
                BTreeSet::from(["*".to_owned()])
            },
            command_finished: !state.events.command_finished.is_empty(),
        }
    }

    pub(crate) fn callback_guard(&self) -> Option<CallGuard> {
        let runtime = self.0.as_ref()?;
        let runtime = runtime.borrow();
        Some(CallGuard::new(&runtime.loaded.state))
    }

    pub(crate) fn rebuild(&self) -> Result<()> {
        let Some(runtime) = &self.0 else {
            return Ok(());
        };
        runtime.borrow_mut().rebuild()
    }

    pub(crate) fn close_exec(&self) {
        if let Some(runtime) = &self.0
            && let Ok(runtime) = runtime.try_borrow()
        {
            runtime.close_exec();
        }
    }

    pub(crate) fn take_callback_errors(&self) -> Vec<String> {
        let Some(runtime) = &self.0 else {
            return Vec::new();
        };
        let Ok(runtime) = runtime.try_borrow() else {
            return Vec::new();
        };
        runtime.loaded.state.borrow_mut().take_callback_errors()
    }

    pub(crate) fn script_fatal(&self) -> bool {
        let Some(runtime) = &self.0 else {
            return false;
        };
        let Ok(runtime) = runtime.try_borrow() else {
            return false;
        };
        !runtime.needs_rebuild
            && runtime
                .loaded
                .script
                .with_session(|session| session.is_fatal())
                .unwrap_or(false)
    }

    pub(crate) fn take_ui_fatal(&self) -> bool {
        let Some(runtime) = &self.0 else {
            return false;
        };
        let Ok(mut runtime) = runtime.try_borrow_mut() else {
            return false;
        };
        if runtime.needs_rebuild {
            return false;
        }
        let fatal = runtime
            .loaded
            .script
            .with_session(|session| session.is_fatal())
            .unwrap_or(false);
        if fatal {
            runtime.recover_after_failure();
        }
        fatal
    }

    #[cfg(test)]
    pub(crate) fn render_sidebar(&self) -> SidebarRenderOutcome {
        self.render_sidebar_with_media(&Default::default())
    }

    pub(crate) fn render_sidebar_with_media(
        &self,
        media: &laztty_render::UiMedia,
    ) -> SidebarRenderOutcome {
        let Some(runtime) = &self.0 else {
            return SidebarRenderOutcome {
                el: None,
                error: Some("sidebar rendering is unavailable".into()),
                fatal: false,
                scroll: None,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return SidebarRenderOutcome {
                el: None,
                error: Some(format!("rebuild TypeScript configuration: {error:#}")),
                fatal: false,
                scroll: None,
            };
        }
        let result = {
            let runtime_ref = runtime.borrow();
            let Some(func) = runtime_ref.sidebar_render() else {
                return SidebarRenderOutcome {
                    el: None,
                    error: Some("sidebar.render is not configured".into()),
                    fatal: false,
                    scroll: None,
                };
            };
            runtime_ref
                .loaded
                .script
                .set_reduced_motion(media.reduced_motion());
            runtime_ref.loaded.state.borrow_mut().media = media.clone();
            runtime_ref.loaded.state.borrow_mut().clear_pending_scroll();
            let _guard = CallGuard::new(&runtime_ref.loaded.state);
            runtime_ref
                .loaded
                .script
                .try_render_fn::<laztty_render::UiState>(true, &func, &[])
        };
        let scroll = runtime
            .borrow()
            .loaded
            .state
            .borrow_mut()
            .take_pending_scroll();
        match result {
            Ok(el) => SidebarRenderOutcome {
                el: Some(el.unwrap_or_else(laztty_render::col)),
                error: None,
                fatal: false,
                scroll,
            },
            Err(error) => {
                let fatal = is_fatal(&error);
                if fatal {
                    runtime.borrow_mut().recover_after_failure();
                }
                SidebarRenderOutcome {
                    el: None,
                    error: Some(script_error(error).to_string()),
                    fatal,
                    scroll: None,
                }
            }
        }
    }

    pub(crate) fn vm_calls(&self) -> u64 {
        let Some(runtime) = &self.0 else {
            return 0;
        };
        runtime.borrow().loaded.script.metrics().vm_calls
    }

    pub(crate) fn set_view(&self, view: ScriptView) {
        if let Some(runtime) = &self.0
            && let Ok(mut runtime) = runtime.try_borrow_mut()
        {
            runtime.set_view(view);
        }
    }

    pub(crate) fn set_waker(&self, waker: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Some(runtime) = &self.0
            && let Ok(mut runtime) = runtime.try_borrow_mut()
        {
            runtime.set_waker(waker);
        }
    }

    pub(crate) fn sidebar_render(&self) -> Option<JsFn> {
        let runtime = self.0.as_ref()?;
        runtime.borrow().sidebar_render()
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        let runtime = self.0.as_ref()?;
        runtime.borrow().deadline()
    }

    pub(crate) fn poll(&self, now: Instant) -> PollOutcome {
        let Some(runtime) = &self.0 else {
            return PollOutcome {
                actions: Vec::new(),
                source_pane: None,
                entered: false,
                error: None,
            };
        };
        runtime.borrow_mut().poll(now)
    }

    pub(crate) fn take_pending_actions(&self) -> Vec<Action> {
        let Some(runtime) = &self.0 else {
            return Vec::new();
        };
        runtime.borrow().pending_actions()
    }

    fn dispatch_error_outcome(
        &self,
        runtime: &Rc<RefCell<Runtime>>,
        result: std::result::Result<(Vec<Action>, bool), (Vec<Action>, ScriptError)>,
        context: String,
    ) -> DispatchOutcome {
        match result {
            Ok((actions, async_pending)) => DispatchOutcome {
                actions,
                error: None,
                async_pending,
            },
            Err((actions, error)) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                DispatchOutcome {
                    actions,
                    error: Some(script_error(error).context(context)),
                    async_pending: false,
                }
            }
        }
    }

    pub(crate) fn dispatch(&self, event: &PaneEvent, user_vars: &UserVars) -> DispatchOutcome {
        let Some(runtime) = &self.0 else {
            return DispatchOutcome {
                actions: Vec::new(),
                error: None,
                async_pending: false,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
                async_pending: false,
            };
        }
        let result = {
            let runtime = runtime.borrow();
            runtime.dispatch(event, user_vars)
        };
        let context = match &event.event {
            ShellEvent::UserVarSet { name, .. } => {
                format!("TypeScript handler for user variable {name:?}")
            }
            ShellEvent::CommandFinished { .. } => {
                "TypeScript handler for command completion".to_owned()
            }
            ShellEvent::DesktopNotification { .. } => "desktop notification".to_owned(),
        };
        self.dispatch_error_outcome(runtime, result, context)
    }

    pub(crate) fn dispatch_tabs_changed(&self) -> DispatchOutcome {
        let Some(runtime) = &self.0 else {
            return DispatchOutcome {
                actions: Vec::new(),
                error: None,
                async_pending: false,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
                async_pending: false,
            };
        }
        let result = runtime.borrow().dispatch_tabs_changed();
        self.dispatch_error_outcome(runtime, result, "TypeScript handler for tab changes".into())
    }

    pub(crate) fn dispatch_focus_changed(&self, focused: bool) -> DispatchOutcome {
        let Some(runtime) = &self.0 else {
            return DispatchOutcome {
                actions: Vec::new(),
                error: None,
                async_pending: false,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
                async_pending: false,
            };
        }
        let registrations = {
            let runtime_ref = runtime.borrow();
            let state = runtime_ref.loaded.state.borrow();
            state
                .events
                .focus_changed
                .iter()
                .map(|registration| (registration.id, registration.func.clone()))
                .collect::<Vec<_>>()
        };
        let mut event = BTreeMap::new();
        event.insert("focused".into(), Data::Bool(focused));
        let result = {
            let runtime_ref = runtime.borrow();
            runtime_ref.dispatch_registrations(registrations, &Data::Map(event), None)
        };
        self.dispatch_error_outcome(
            runtime,
            result,
            "TypeScript handler for focus changes".into(),
        )
    }

    #[cfg(test)]
    fn set_clock(&self, clock: budget::Clock) {
        if let Some(runtime) = &self.0 {
            runtime.borrow_mut().clock = clock;
        }
    }

    /// Runs the function bound to a key.
    pub(crate) fn key(
        &self,
        index: usize,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> Result<KeyResult> {
        let runtime = self
            .0
            .as_ref()
            .context("no TypeScript key function is loaded")?;
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return Err(error.context("TypeScript key function"));
        }
        let result = {
            let runtime_ref = runtime.borrow();
            runtime_ref.key(index, pane_id, user_vars)
        };
        match result {
            Ok(result) => Ok(result),
            Err(error) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                Err(script_error(error).context("TypeScript key function"))
            }
        }
    }
}

impl ResumeReview {
    pub(crate) fn first_inspection(&mut self, pane: u64) -> bool {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.panes.entry(pane) {
            entry.insert(false);
            true
        } else {
            false
        }
    }

    /// Calls the function once per pane, only for a candidate the server
    /// marked eligible. Anything other than an explicit "skip" or "auto" keeps
    /// the human review, and "auto" never grants execution by itself.
    pub(crate) fn decide(&mut self, prompt: &ProgramPrompt) -> ResumeChoice {
        let already_reviewed = std::mem::replace(self.panes.entry(prompt.pane).or_default(), true);
        if already_reviewed || !prompt.policy_eligible || prompt.reason.is_some() {
            return ResumeChoice::Ask;
        }
        let Some(image) = prompt.image.as_deref() else {
            return ResumeChoice::Ask;
        };
        let mut candidate = BTreeMap::new();
        candidate.insert("executable".into(), Data::String(image.to_owned()));
        candidate.insert(
            "owner".into(),
            Data::String(if prompt.job { "shell" } else { "root" }.into()),
        );
        candidate.insert("cwd".into(), Data::String(prompt.cwd.clone()));
        candidate.insert(
            "argv".into(),
            Data::List(
                prompt
                    .argv
                    .iter()
                    .map(|arg| Data::String(arg.clone()))
                    .collect(),
            ),
        );
        let data = Data::Map(candidate);
        let runtime = &self.runtime;
        if let Err(error) = runtime.borrow_mut().rebuild() {
            tracing::warn!("rebuild configuration VM: {error:#}");
            return ResumeChoice::Ask;
        }
        let result = {
            let runtime = runtime.borrow();
            runtime.resume(&data)
        };
        match result {
            Ok(choice) => choice,
            Err(error) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                ResumeChoice::Ask
            }
        }
    }
}

fn is_promise(ctx: &rune_psychoscript::HostCtx<'_>, value: Val) -> bool {
    ctx.is_object(value)
        && ctx
            .obj_get_str(value, "then")
            .is_some_and(|then| ctx.is_fn(then))
}

fn read_callback_result(
    ctx: &rune_psychoscript::HostCtx<'_>,
    value: Val,
    allow_promise: bool,
) -> std::result::Result<(Data, bool), String> {
    if value.is_null() {
        return Err("null is not a valid callback result".to_owned());
    }
    if is_promise(ctx, value) {
        return if allow_promise {
            Ok((Data::Nil, true))
        } else {
            Err("async handlers are unsupported".to_owned())
        };
    }
    if value.is_undefined() {
        return Ok((Data::Nil, false));
    }
    if let Some(text) = ctx.as_str(value) {
        return Ok((Data::String(text), false));
    }
    if ctx.is_plain_object(value)
        && let Some(id) = ctx
            .obj_get_str(value, api::ACTION_KEY)
            .and_then(|id| id.as_i64())
            .and_then(|id| usize::try_from(id).ok())
    {
        let mut map = BTreeMap::new();
        map.insert(api::ACTION_KEY.to_owned(), Data::Integer(id as i64));
        return Ok((Data::Map(map), false));
    }
    Err("expected a laztty action, \"pass\", or undefined".to_owned())
}

fn call_js(
    script: &Script,
    func: &JsFn,
    data: &Data,
    allow_promise: bool,
) -> std::result::Result<(Data, bool), ScriptError> {
    let result = script.eval_fn_with(
        func,
        |ctx| [data.to_val(ctx)],
        |ctx, value| read_callback_result(ctx, value, allow_promise),
    );
    match result {
        Ok(Ok(data)) => Ok(data),
        Ok(Err(message)) => Err(ScriptError::new(ErrorKind::Runtime, message)),
        Err(error) => Err(error),
    }
}

/// Like [`call_js`] with promises allowed. When the call returns a promise,
/// `origin` records its pane until the promise settles.
fn call_js_from(
    script: &Script,
    func: &JsFn,
    data: &Data,
    origin: Option<(&Rc<RefCell<State>>, u64)>,
) -> std::result::Result<(Data, bool), ScriptError> {
    let result = script.eval_fn_with(
        func,
        |ctx| [data.to_val(ctx)],
        |ctx, value| {
            let result = read_callback_result(ctx, value, true);
            if let (Ok((_, true)), Some((state, pane))) = (&result, origin) {
                track_async_origin(ctx, value, state, pane);
            }
            result
        },
    );
    match result {
        Ok(Ok(data)) => Ok(data),
        Ok(Err(message)) => Err(ScriptError::new(ErrorKind::Runtime, message)),
        Err(error) => Err(error),
    }
}

fn track_async_origin(
    ctx: &mut rune_psychoscript::HostCtx<'_>,
    promise: Val,
    state: &Rc<RefCell<State>>,
    pane: u64,
) {
    let Some(finally) = ctx
        .obj_get_str(promise, "finally")
        .filter(|finally| ctx.is_fn(*finally))
    else {
        return;
    };
    let origins = state.borrow().async_origins.clone();
    let token = origins.begin(pane);
    let settled = origins.clone();
    let settle = ctx.new_local_fn("settle", move |_, _| {
        settled.end(token);
        Ok(Val::UNDEFINED)
    });
    // `finally` passes a rejection on, so it is still reported as unhandled.
    if ctx.call_fn_val(finally, promise, &[settle]).is_err() {
        origins.end(token);
    }
}

fn decode_event_result(
    state: &Rc<RefCell<State>>,
    value: Data,
) -> std::result::Result<Option<Action>, ScriptError> {
    match value {
        Data::Nil => Ok(None),
        Data::Map(_) => api::action_from_data(state, &value)
            .map(Some)
            .map_err(|message| ScriptError::new(ErrorKind::Runtime, message)),
        _ => Err(ScriptError::new(
            ErrorKind::Runtime,
            "expected a laztty action",
        )),
    }
}

fn decode_key_result(
    state: &Rc<RefCell<State>>,
    value: Data,
) -> std::result::Result<KeyResult, ScriptError> {
    match value {
        Data::Nil => Ok(KeyResult::Consumed),
        Data::String(text) if text == "pass" => Ok(KeyResult::Pass),
        Data::Map(_) => api::action_from_data(state, &value)
            .map(KeyResult::Action)
            .map_err(|message| ScriptError::new(ErrorKind::Runtime, message)),
        _ => Err(ScriptError::new(
            ErrorKind::Runtime,
            "expected a laztty action, \"pass\", or undefined",
        )),
    }
}

fn build_tables(state: &State) -> HashMap<String, Vec<Binding>> {
    let mut tables = HashMap::new();
    for (mode, mappings) in &state.mappings {
        let bindings: Vec<_> = mappings
            .values()
            .map(|binding| Binding {
                keys: binding.keys.clone(),
                lhs: binding.lhs.clone(),
                action: binding.action.clone(),
                desc: binding.desc.clone(),
                nowait: binding.nowait,
            })
            .collect();
        if !bindings.is_empty() {
            tables.insert(mode.clone(), bindings);
        }
    }
    tables
}

fn start_wrap_actions(
    ctx: &mut rune_psychoscript::HostCtx<'_>,
) -> std::result::Result<(), rune_psychoscript::JsError> {
    let wrap = ctx
        .eval_module(
            r#"
return (orig, runResult) => {
  if (typeof orig !== "function") return orig;
  let requested = null;
  const targets = new Map();
  const report = (err) => {
    if (typeof __laztty_callback_error !== "function") return;
    try {
      const message = err && err.message !== undefined ? String(err.message) : String(err);
      __laztty_callback_error(message);
    } catch (_) {}
  };
  const run = (value) => {
    if (value === undefined || value === null) return value;
    try { runResult(value); } catch (err) { report(err); }
    return value;
  };
  const wrapPromise = (promise) => promise.then(
    (value) => run(value),
    (err) => { report(err); return undefined; }
  );
  const wrapPress = (fn) => function(...args) {
    let result;
    try {
      result = fn.apply(this, args);
    } catch (err) {
      report(err);
      return undefined;
    }
    if (result && typeof result === "object" && typeof result.then === "function") {
      return wrapPromise(result);
    }
    return run(result);
  };
  const wrapHover = (fn) => function(...args) {
    try {
      const result = fn.apply(this, args);
      if (result && typeof result === "object" && typeof result.then === "function") {
        return result.then(undefined, report);
      }
      return result;
    } catch (err) {
      report(err);
      return undefined;
    }
  };
  const wrapProps = (obj) => {
    if (!obj || typeof obj !== "object") return obj;
    const hasPress = typeof obj.onPress === "function";
    const hasMiddle = typeof obj.onMiddlePress === "function";
    const callbacks = ["onHover", "onDrag", "onScroll", "onVisibleRows", "onLink"];
    const hasScroll = Object.prototype.hasOwnProperty.call(obj, "scrollIntoView");
    const align = obj.textAlign === "left" ? "start" : obj.textAlign === "right" ? "end" : obj.textAlign;
    if (hasScroll && obj.key !== undefined && obj.key !== null) {
      const keyText = String(obj.key);
      if (obj.scrollIntoView === true) {
        if (targets.get(keyText) !== true || requested !== keyText) {
          targets.set(keyText, true);
          requested = keyText;
          if (typeof __laztty_scroll_into_view === "function") {
            try { __laztty_scroll_into_view(keyText); } catch (err) { report(err); }
          }
        }
      } else {
        targets.set(keyText, false);
        if (requested === keyText) requested = null;
      }
    }
    if (!hasPress && !hasMiddle && !hasScroll && align === obj.textAlign && !callbacks.some(k => typeof obj[k] === "function")) return obj;
    const copy = {};
    for (const k in obj) copy[k] = obj[k];
    if (hasPress) copy.onPress = wrapPress(obj.onPress);
    if (hasMiddle) copy.onMiddlePress = wrapPress(obj.onMiddlePress);
    for (const k of callbacks) if (typeof obj[k] === "function") copy[k] = wrapHover(obj[k]);
    if (hasScroll) delete copy.scrollIntoView;
    if (align !== obj.textAlign) copy.textAlign = align;
    return copy;
  };
  return {
    styled: function(tag, style, props, ...children) {
      return orig(tag, wrapProps(style), wrapProps(props), ...children);
    },
    plain: function(tag, props, ...children) {
      return orig(tag, wrapProps(props), ...children);
    }
  };
};
"#,
            "laztty_jsx_wrap",
        )
        .map_err(|error| rune_psychoscript::JsError::runtime(ctx.format_val(error)))?;
    let run_result = ctx
        .get_global("__laztty_run_result")
        .unwrap_or(Val::UNDEFINED);
    for name in ["__rune_jsx_s", "__rune_jsx"] {
        let Some(original) = ctx.get_global(name) else {
            continue;
        };
        let wrapped = ctx
            .call_fn_val(wrap, Val::UNDEFINED, &[original, run_result])
            .map_err(|error| rune_psychoscript::JsError::runtime(ctx.format_val(error)))?;
        let field = if name == "__rune_jsx_s" {
            "styled"
        } else {
            "plain"
        };
        let selected = ctx.obj_get_str(wrapped, field).unwrap_or(Val::UNDEFINED);
        ctx.set_global(name, selected);
    }
    Ok(())
}

struct LogSink {
    active: bool,
    buffer: Vec<(rune_psychoscript::LogLevel, String)>,
}

impl LogSink {
    fn new() -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            active: false,
            buffer: Vec::new(),
        }))
    }

    fn emit(&mut self, level: rune_psychoscript::LogLevel, message: &str) {
        if self.active {
            log_script_message(level, message);
        } else {
            self.buffer.push((level, message.to_owned()));
        }
    }

    fn activate(&mut self) {
        self.active = true;
        for (level, message) in self.buffer.drain(..) {
            log_script_message(level, &message);
        }
    }
}

fn log_script_message(level: rune_psychoscript::LogLevel, message: &str) {
    match level {
        rune_psychoscript::LogLevel::Info => {
            tracing::info!(target: "laztty::config", "{message}")
        }
        rune_psychoscript::LogLevel::Warn => {
            tracing::warn!(target: "laztty::config", "{message}")
        }
        rune_psychoscript::LogLevel::Error => {
            tracing::error!(target: "laztty::config", "{message}")
        }
    }
}

struct Attempt {
    state: Rc<RefCell<State>>,
    script: Script,
    log_sink: Rc<RefCell<LogSink>>,
    error: Option<ScriptError>,
    time_limit: Option<u32>,
    /// The limit the VM was built with, which it keeps for every later call.
    slice: Duration,
}

fn evaluate_attempt(sources: Sources, slice: Duration) -> Attempt {
    let state = Rc::new(RefCell::new(State::new()));
    let setup_state = Rc::clone(&state);
    let log_sink = LogSink::new();
    let option_log = Rc::clone(&log_sink);
    let options = ScriptOptions::new()
        .with_ui(true)
        .strict_props(true)
        .time_limit(slice)
        .memory_limit(MEMORY_LIMIT)
        .on_log(move |level, message| option_log.borrow_mut().emit(level, message))
        .setup(move |host| api::install_module(host, Rc::clone(&setup_state)))
        .start(|ctx, _, _| start_wrap_actions(ctx));
    let options = elements::register(options, &state);
    let script = Script::with_options("laztty-config", sources, options);
    let error = script.error();
    let time_limit = state.borrow().config.time_limit();
    Attempt {
        state,
        script,
        log_sink,
        error,
        time_limit,
        slice,
    }
}

fn finish_loaded(
    attempt: Attempt,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(Loaded, Config)> {
    let Attempt {
        state,
        script,
        log_sink,
        error,
        time_limit,
        slice,
    } = attempt;
    let time_limit = Duration::from_millis(u64::from(time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS)));
    state
        .borrow_mut()
        .set_overrun_limit((slice > time_limit).then_some(time_limit));
    if let Some(error) = error {
        log_sink.borrow_mut().activate();
        return Err(script_error(error));
    }
    if let Some(waker) = waker {
        script.set_waker(waker);
    }
    let result = (|| -> Result<(Loaded, Config)> {
        let handle = state
            .borrow()
            .keymap_handle
            .context("keymap module is missing")?;
        let timeout =
            api::read_keymap_options(&script, handle).map_err(|message| anyhow!(message))?;
        let (mut config, callbacks) = {
            let mut state = state.borrow_mut();
            std::mem::take(&mut state.config).finish()
        };
        let tables = {
            let state = state.borrow();
            build_tables(&state)
        };
        config.keymap = KeyMap::compile(tables, timeout)?;
        state.borrow_mut().finish_loading();
        Ok((
            Loaded {
                state,
                script,
                time_limit,
                resume_callback: callbacks.resume,
                sidebar_render: callbacks.sidebar_render,
                open_link: callbacks.open_link,
            },
            config,
        ))
    })();
    log_sink.borrow_mut().activate();
    result
}

fn timeout_hint(error: anyhow::Error) -> anyhow::Error {
    anyhow!("{error:#}; raise script.timeLimit to allow longer configuration loading")
}

fn retry_configured_limit(limit_ms: u32, retry_ms: u32, retry_limit: Option<u32>) -> Option<u32> {
    retry_limit
        .filter(|&limit| limit > DEFAULT_TIME_LIMIT_MS && limit != retry_ms && limit != limit_ms)
}

fn finish_timed_out_attempt(
    sources: Sources,
    error: ScriptError,
    limit_ms: u32,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(Loaded, Config)> {
    let original = script_error(error);
    let retry_ms = limit_ms.max(LOADING_RETRY_TIME_LIMIT_MS);
    let retry = evaluate_attempt(sources.clone(), Duration::from_millis(u64::from(retry_ms)));
    let configured = retry_configured_limit(limit_ms, retry_ms, retry.time_limit);
    if let Some(configured) = configured
        && retry
            .error
            .as_ref()
            .is_none_or(|error| error.kind == ErrorKind::Timeout)
    {
        let attempt = evaluate_attempt(sources, Duration::from_millis(u64::from(configured)));
        match attempt.error.clone() {
            None => return finish_loaded(attempt, waker),
            Some(error) if error.kind == ErrorKind::Timeout => {
                if retry.error.is_none() {
                    if retry_ms > configured {
                        tracing::warn!(
                            "configuration loading exceeded script.timeLimit ({configured} ms); loaded with {retry_ms} ms"
                        );
                    }
                    return finish_loaded(retry, waker);
                }
                return Err(timeout_hint(script_error(error)));
            }
            Some(error) => {
                attempt.log_sink.borrow_mut().activate();
                return Err(script_error(error));
            }
        }
    }
    if let Some(retry_error) = retry.error.clone() {
        if retry_error.kind != ErrorKind::Timeout {
            retry.log_sink.borrow_mut().activate();
            return Err(script_error(retry_error));
        }
        return Err(timeout_hint(original));
    }
    let effective_limit = retry.time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS);
    if retry_ms > effective_limit {
        tracing::warn!(
            "configuration loading exceeded script.timeLimit ({effective_limit} ms); loaded with {retry_ms} ms"
        );
    }
    finish_loaded(retry, waker)
}

fn build_loaded(
    sources: Sources,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(Loaded, Config)> {
    let first = evaluate_attempt(
        sources.clone(),
        Duration::from_millis(u64::from(DEFAULT_TIME_LIMIT_MS)),
    );
    match first.error.clone() {
        None => {
            let limit = first.time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS);
            if limit == DEFAULT_TIME_LIMIT_MS {
                return finish_loaded(first, waker);
            }
            let second = evaluate_attempt(sources.clone(), Duration::from_millis(u64::from(limit)));
            match second.error.clone() {
                None => finish_loaded(second, waker),
                Some(error) if error.kind == ErrorKind::Timeout => {
                    if limit >= LOADING_RETRY_TIME_LIMIT_MS {
                        Err(timeout_hint(script_error(error)))
                    } else {
                        finish_timed_out_attempt(sources, error, limit, waker)
                    }
                }
                Some(error) => {
                    second.log_sink.borrow_mut().activate();
                    Err(script_error(error))
                }
            }
        }
        Some(error) if error.kind == ErrorKind::Timeout => {
            let configured = first.time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS);
            if first
                .time_limit
                .is_some_and(|limit| limit > DEFAULT_TIME_LIMIT_MS)
            {
                let attempt = evaluate_attempt(
                    sources.clone(),
                    Duration::from_millis(u64::from(configured)),
                );
                match attempt.error.clone() {
                    None => finish_loaded(attempt, waker),
                    Some(error) if error.kind == ErrorKind::Timeout => {
                        if configured >= LOADING_RETRY_TIME_LIMIT_MS {
                            Err(timeout_hint(script_error(error)))
                        } else {
                            finish_timed_out_attempt(sources, error, configured, waker)
                        }
                    }
                    Some(error) => {
                        attempt.log_sink.borrow_mut().activate();
                        Err(script_error(error))
                    }
                }
            } else {
                finish_timed_out_attempt(sources, error, configured, waker)
            }
        }
        Some(error) => {
            first.log_sink.borrow_mut().activate();
            Err(script_error(error))
        }
    }
}

type LoadedConfig = (Config, crate::config::ConfigFiles);

pub(super) fn evaluate(path: &Path, source: &str) -> (Result<LoadedConfig>, Vec<PathBuf>) {
    let (loaded_sources, watch) = load::load_sources_with_watch(path, source);
    let result = loaded_sources.and_then(|(sources, files)| {
        let rebuild_sources = sources.clone();
        let (loaded, mut config) = build_loaded(sources, None)?;
        config.shell_handlers = ShellHandlers::new(Runtime {
            sources: rebuild_sources,
            loaded,
            needs_rebuild: false,
            rebuild_failures: 0,
            resume_taken: false,
            started: Instant::now(),
            waker: None,
            clock: budget::thread_cpu,
        });
        Ok((config, files))
    });
    (result, watch)
}

#[cfg(test)]
mod tests;
