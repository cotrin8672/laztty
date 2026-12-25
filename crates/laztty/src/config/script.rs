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
mod exec;
mod keys;
pub(super) mod load;
mod options;
mod state;

pub(crate) use state::{ScriptPane, ScriptProgress, ScriptTab, ScriptView};

const DEFAULT_TIME_LIMIT_MS: u32 = 100;
const PROBE_TIME_LIMIT: Duration = Duration::from_millis(1000);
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
    resume_taken: bool,
    started: Instant,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct Loaded {
    state: Rc<RefCell<State>>,
    script: Script,
    resume_callback: Option<JsFn>,
    sidebar_render: Option<JsFn>,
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
    pub entered: bool,
    pub error: Option<anyhow::Error>,
}

pub(crate) struct SidebarRenderOutcome {
    pub el: Option<laztty_render::El>,
    pub error: Option<String>,
    pub fatal: bool,
}

/// Lives only in the window opened by `session recover`, not in a session or its wire format.
pub(crate) struct ResumeReview {
    runtime: Rc<RefCell<Runtime>>,
    panes: BTreeMap<u64, bool>,
}

pub(crate) struct DispatchOutcome {
    pub actions: Vec<Action>,
    pub error: Option<anyhow::Error>,
}

struct CallGuard {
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

impl Runtime {
    fn rebuild(&mut self) -> Result<()> {
        if !self.needs_rebuild {
            return Ok(());
        }
        if let Ok(state) = self.loaded.state.try_borrow() {
            state.exec.close();
        }
        let view = self.loaded.state.borrow().view.clone();
        let (loaded, _) = build_loaded(self.sources.clone())?;
        loaded.state.borrow_mut().view = view;
        if let Some(waker) = &self.waker {
            loaded.script.set_waker(waker.clone());
        }
        self.loaded = loaded;
        self.started = Instant::now();
        self.needs_rebuild = false;
        Ok(())
    }

    fn recover_after_failure(&mut self) {
        self.needs_rebuild = true;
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
        let deadline = self.loaded.script.next_deadline()?;
        self.started
            .checked_add(Duration::from_secs_f64(deadline.max(0.0)))
    }

    fn poll(&mut self, now: Instant) -> PollOutcome {
        if let Err(error) = self.rebuild() {
            return PollOutcome {
                actions: Vec::new(),
                entered: false,
                error: Some(error.context("rebuild TypeScript configuration")),
            };
        }
        let now_secs = now.saturating_duration_since(self.started).as_secs_f64();
        let mut tx = Default::default();
        let entered = self.loaded.script.poll(now_secs, &mut tx);
        let actions = self.loaded.state.borrow_mut().take_pending_actions();
        let fatal = self
            .loaded
            .script
            .with_ctx(|ctx| ctx.is_fatal())
            .unwrap_or(false);
        if fatal {
            self.needs_rebuild = true;
            self.loaded.state.borrow_mut().exec.close();
            return PollOutcome {
                actions,
                entered: true,
                error: Some(anyhow!(
                    "TypeScript timer callback stopped by the time or memory limit"
                )),
            };
        }
        let entered = entered || !actions.is_empty();
        PollOutcome {
            actions,
            entered,
            error: None,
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
            Ok(value) => value,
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
    ) -> std::result::Result<Vec<Action>, (Vec<Action>, ScriptError)> {
        i64::try_from(event.pane_id).map_err(|_| {
            (
                Vec::new(),
                ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range"),
            )
        })?;
        let pane = self.pane_data(event.pane_id, user_vars);
        let (registrations, data) = match &event.event {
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
        self.dispatch_registrations(registrations, &data)
    }

    fn dispatch_registrations(
        &self,
        registrations: Vec<(u64, JsFn)>,
        data: &Data,
    ) -> std::result::Result<Vec<Action>, (Vec<Action>, ScriptError)> {
        let mut actions = Vec::new();
        for (id, func) in registrations {
            if !self.registration_active(id) {
                continue;
            }
            let guard = CallGuard::new(&self.loaded.state);
            let value = match call_js(&self.loaded.script, &func, data, true) {
                Ok(value) => value,
                Err(error) => {
                    drop(guard);
                    actions.extend(self.pending_actions());
                    return Err((actions, error));
                }
            };
            actions.extend(self.pending_actions());
            let decoded = decode_event_result(&self.loaded.state, value);
            drop(guard);
            match decoded {
                Ok(Some(action)) => actions.push(action),
                Ok(None) => {}
                Err(error) => return Err((actions, error)),
            }
        }
        Ok(actions)
    }

    fn dispatch_tabs_changed(
        &self,
    ) -> std::result::Result<Vec<Action>, (Vec<Action>, ScriptError)> {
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
        for (id, func) in registrations {
            if !self.registration_active(id) {
                continue;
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
            let value = match value {
                Ok(Ok(value)) => value,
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
            actions.extend(self.pending_actions());
            let decoded = decode_event_result(&self.loaded.state, value);
            drop(guard);
            match decoded {
                Ok(Some(action)) => actions.push(action),
                Ok(None) => {}
                Err(error) => return Err((actions, error)),
            }
        }
        Ok(actions)
    }

    fn resume(&self, data: &Data) -> std::result::Result<bool, ScriptError> {
        let Some(func) = self.loaded.resume_callback.clone() else {
            return Ok(false);
        };
        let guard = CallGuard::new(&self.loaded.state);
        let value = call_js(&self.loaded.script, &func, data, false)?;
        drop(guard);
        Ok(matches!(value, Data::String(text) if text == "skip"))
    }
}

impl ShellHandlers {
    fn new(runtime: Runtime) -> Self {
        Self(Some(Rc::new(RefCell::new(runtime))))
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
            user_vars: if state.events.user_var_changed.is_empty() {
                BTreeSet::new()
            } else {
                BTreeSet::from(["*".to_owned()])
            },
            command_finished: !state.events.command_finished.is_empty(),
        }
    }

    pub(crate) fn render_sidebar(&self) -> SidebarRenderOutcome {
        let Some(runtime) = &self.0 else {
            return SidebarRenderOutcome {
                el: None,
                error: Some("sidebar rendering is unavailable".into()),
                fatal: false,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return SidebarRenderOutcome {
                el: None,
                error: Some(format!("rebuild TypeScript configuration: {error:#}")),
                fatal: false,
            };
        }
        let result = {
            let runtime_ref = runtime.borrow();
            let Some(func) = runtime_ref.sidebar_render() else {
                return SidebarRenderOutcome {
                    el: None,
                    error: Some("sidebar.render is not configured".into()),
                    fatal: false,
                };
            };
            runtime_ref
                .loaded
                .script
                .try_render_fn::<laztty_render::UiState>(true, &func, &[])
        };
        match result {
            Ok(el) => SidebarRenderOutcome {
                el: Some(el.unwrap_or_else(laztty_render::col)),
                error: None,
                fatal: false,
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
        result: std::result::Result<Vec<Action>, (Vec<Action>, ScriptError)>,
        context: String,
    ) -> DispatchOutcome {
        match result {
            Ok(actions) => DispatchOutcome {
                actions,
                error: None,
            },
            Err((actions, error)) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                DispatchOutcome {
                    actions,
                    error: Some(script_error(error).context(context)),
                }
            }
        }
    }

    pub(crate) fn dispatch(&self, event: &PaneEvent, user_vars: &UserVars) -> DispatchOutcome {
        let Some(runtime) = &self.0 else {
            return DispatchOutcome {
                actions: Vec::new(),
                error: None,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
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
        };
        self.dispatch_error_outcome(runtime, result, context)
    }

    pub(crate) fn dispatch_tabs_changed(&self) -> DispatchOutcome {
        let Some(runtime) = &self.0 else {
            return DispatchOutcome {
                actions: Vec::new(),
                error: None,
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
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
            };
        };
        if let Err(error) = runtime.borrow_mut().rebuild() {
            return DispatchOutcome {
                actions: Vec::new(),
                error: Some(error.context("rebuild TypeScript configuration")),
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
            runtime_ref.dispatch_registrations(registrations, &Data::Map(event))
        };
        self.dispatch_error_outcome(
            runtime,
            result,
            "TypeScript handler for focus changes".into(),
        )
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

    /// Never grants execution. Anything other than an explicit skip keeps the human review.
    pub(crate) fn skips(&mut self, prompt: &ProgramPrompt) -> bool {
        let already_reviewed = std::mem::replace(self.panes.entry(prompt.pane).or_default(), true);
        if already_reviewed || !prompt.policy_eligible || prompt.reason.is_some() {
            return false;
        }
        let Some(image) = prompt.image.as_deref() else {
            return false;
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
            return false;
        }
        let result = {
            let runtime = runtime.borrow();
            runtime.resume(&data)
        };
        match result {
            Ok(skip) => skip,
            Err(error) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                false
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
) -> std::result::Result<Data, String> {
    if value.is_null() {
        return Err("null is not a valid callback result".to_owned());
    }
    if is_promise(ctx, value) {
        return if allow_promise {
            Ok(Data::Nil)
        } else {
            Err("async handlers are unsupported".to_owned())
        };
    }
    if value.is_undefined() {
        return Ok(Data::Nil);
    }
    if let Some(text) = ctx.as_str(value) {
        return Ok(Data::String(text));
    }
    if ctx.is_plain_object(value)
        && let Some(id) = ctx
            .obj_get_str(value, api::ACTION_KEY)
            .and_then(|id| id.as_i64())
            .and_then(|id| usize::try_from(id).ok())
    {
        let mut map = BTreeMap::new();
        map.insert(api::ACTION_KEY.to_owned(), Data::Integer(id as i64));
        return Ok(Data::Map(map));
    }
    Err("expected a laztty action, \"pass\", or undefined".to_owned())
}

fn call_js(
    script: &Script,
    func: &JsFn,
    data: &Data,
    allow_promise: bool,
) -> std::result::Result<Data, ScriptError> {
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
  const wrapPress = (fn) => function(...args) {
    const result = fn.apply(this, args);
    if (result && typeof result === "object" && typeof result.then === "function") {
      return result.then((value) => {
        if (value !== undefined && value !== null) runResult(value);
        return value;
      });
    }
    if (result !== undefined && result !== null) runResult(result);
    return result;
  };
  const wrapProps = (obj) => {
    if (!obj || typeof obj !== "object") return obj;
    const hasPress = typeof obj.onPress === "function";
    const align = obj.textAlign === "left" ? "start" : obj.textAlign === "right" ? "end" : obj.textAlign;
    if (!hasPress && align === obj.textAlign) return obj;
    const copy = {};
    for (const k in obj) copy[k] = obj[k];
    if (hasPress) copy.onPress = wrapPress(obj.onPress);
    if (align !== obj.textAlign) copy.textAlign = align;
    return copy;
  };
  return function(tag, style, props, ...children) {
    return orig(tag, wrapProps(style), wrapProps(props), ...children);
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
        ctx.set_global(name, wrapped);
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
}

fn evaluate_attempt(sources: Sources, time_limit: Duration) -> Attempt {
    let state = Rc::new(RefCell::new(State::new()));
    let setup_state = Rc::clone(&state);
    let log_sink = LogSink::new();
    let option_log = Rc::clone(&log_sink);
    let options = ScriptOptions::new()
        .with_ui(true)
        .strict_props(true)
        .time_limit(time_limit)
        .memory_limit(MEMORY_LIMIT)
        .on_log(move |level, message| option_log.borrow_mut().emit(level, message))
        .setup(move |host| api::install_module(host, Rc::clone(&setup_state)))
        .start(|ctx, _, _| start_wrap_actions(ctx));
    let script = Script::with_options("laztty-config", sources, options);
    let error = script.error();
    let time_limit = state.borrow().config.time_limit();
    Attempt {
        state,
        script,
        log_sink,
        error,
        time_limit,
    }
}

fn finish_loaded(attempt: Attempt) -> Result<(Loaded, Config)> {
    let Attempt {
        state,
        script,
        log_sink,
        error,
        ..
    } = attempt;
    if let Some(error) = error {
        log_sink.borrow_mut().activate();
        return Err(script_error(error));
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
                resume_callback: callbacks.resume,
                sidebar_render: callbacks.sidebar_render,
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

fn build_loaded(sources: Sources) -> Result<(Loaded, Config)> {
    let first = evaluate_attempt(
        sources.clone(),
        Duration::from_millis(u64::from(DEFAULT_TIME_LIMIT_MS)),
    );
    match first.error.clone() {
        None => {
            let limit = first.time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS);
            if limit == DEFAULT_TIME_LIMIT_MS {
                return finish_loaded(first);
            }
            let second = evaluate_attempt(sources, Duration::from_millis(u64::from(limit)));
            finish_loaded(second)
        }
        Some(error) if error.kind == ErrorKind::Timeout => {
            let original = script_error(error);
            let probe = evaluate_attempt(sources.clone(), PROBE_TIME_LIMIT);
            if let Some(probe_error) = probe.error.clone() {
                if probe_error.kind != ErrorKind::Timeout {
                    probe.log_sink.borrow_mut().activate();
                    return Err(script_error(probe_error));
                }
                return Err(timeout_hint(original));
            }
            let limit = probe.time_limit.unwrap_or(DEFAULT_TIME_LIMIT_MS);
            if limit > DEFAULT_TIME_LIMIT_MS {
                let third = evaluate_attempt(sources, Duration::from_millis(u64::from(limit)));
                return finish_loaded(third);
            }
            Err(timeout_hint(original))
        }
        Some(error) => {
            first.log_sink.borrow_mut().activate();
            Err(script_error(error))
        }
    }
}

type LoadedConfig = (Config, Vec<(PathBuf, String)>);

pub(super) fn evaluate(path: &Path, source: &str) -> (Result<LoadedConfig>, Vec<PathBuf>) {
    let (loaded_sources, watch) = load::load_sources_with_watch(path, source);
    let result = loaded_sources.and_then(|(sources, files)| {
        let rebuild_sources = sources.clone();
        let (loaded, mut config) = build_loaded(sources)?;
        config.shell_handlers = ShellHandlers::new(Runtime {
            sources: rebuild_sources,
            loaded,
            needs_rebuild: false,
            resume_taken: false,
            started: Instant::now(),
            waker: None,
        });
        Ok((config, files))
    });
    (result, watch)
}

#[cfg(test)]
mod tests;
