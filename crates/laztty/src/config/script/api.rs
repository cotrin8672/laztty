use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, rc::Rc, time::Duration};

use laztty_session::{Direction, SshHost};
use rune_psychoscript::{Completer, DirectArgs, Host, HostCtx, JsError, JsFn, Val, ValHandle};
use serde::Deserialize;

use super::{
    exec::{ExecManager, ExecRequest},
    keys::{self, Chord},
    options::{self, ConfigBuilder},
    state::{ScriptPane, ScriptTab, ScriptView},
};
use crate::config::{Action, KeyTableActivation, LaunchCommand, SshLaunch};

pub(super) const ACTION_KEY: &str = "__lazttyAction";

#[derive(Clone)]
pub(super) enum StoredRhs {
    Action(ValHandle),
    String(String),
    Handler(usize),
}

#[derive(Clone)]
pub(super) struct StoredBinding {
    pub keys: Vec<Chord>,
    pub lhs: String,
    pub action: Action,
    pub desc: Option<String>,
    pub nowait: bool,
    pub rhs: StoredRhs,
}

pub(super) struct Registration {
    pub id: u64,
    pub func: JsFn,
}

#[derive(Default)]
pub(super) struct Events {
    pub command_finished: Vec<Registration>,
    pub user_var_changed: Vec<Registration>,
    pub tabs_changed: Vec<Registration>,
    pub focus_changed: Vec<Registration>,
    pub next_id: u64,
}

const MAX_CALL_ACTIONS: usize = 1024;
const MAX_CALL_STRING_BYTES: usize = 1024 * 1024;
const MAX_PERSISTENT_ACTIONS: usize = 4096;
const MAX_CALLBACK_ERRORS: usize = 4;

struct CallBudget {
    actions: usize,
    string_bytes: usize,
}

pub(super) struct State {
    pub media: laztty_render::UiMedia,
    pub loading: bool,
    pub config: ConfigBuilder,
    pub actions: Vec<Action>,
    call_actions: Vec<Action>,
    call_base: usize,
    next_call_base: usize,
    pub mappings: BTreeMap<String, BTreeMap<String, StoredBinding>>,
    pub key_callbacks: Vec<JsFn>,
    pub events: Events,
    pub keymap_handle: Option<ValHandle>,
    pub view: ScriptView,
    pub pending_actions: Vec<Action>,
    pub exec: ExecManager,
    pending_exec: Vec<(ExecRequest, Completer)>,
    call: Option<CallBudget>,
    call_depth: usize,
    pending_scroll: Option<String>,
    callback_errors: Vec<String>,
    overrun: OverrunWatch,
    pub async_origins: AsyncOrigins,
}

/// Shell event handlers still awaiting, by token, with the pane whose event
/// started them. Shared with each handler's settle callback, which runs from
/// the VM and must not need a borrow of [`State`].
#[derive(Clone, Default)]
pub(super) struct AsyncOrigins(Rc<RefCell<(u64, BTreeMap<u64, u64>)>>);

impl AsyncOrigins {
    pub(super) fn begin(&self, pane: u64) -> u64 {
        let mut inner = self.0.borrow_mut();
        let token = inner.0;
        inner.0 = token.wrapping_add(1);
        inner.1.insert(token, pane);
        token
    }

    pub(super) fn end(&self, token: u64) {
        self.0.borrow_mut().1.remove(&token);
    }

    /// The panes whose shell event handlers are still awaiting.
    pub(super) fn panes(&self) -> std::collections::BTreeSet<u64> {
        self.0.borrow().1.values().copied().collect()
    }
}

/// The VM stops a call only at the time limit it was built with. A
/// configuration that loaded only with a longer limit keeps that VM, so its
/// callbacks are measured here against `script.timeLimit` instead.
pub(super) struct OverrunWatch {
    pub clock: super::budget::Clock,
    /// Set only when the VM's own limit is longer than `script.timeLimit`.
    pub limit: Option<Duration>,
    started: Option<Duration>,
    overran: bool,
}

impl OverrunWatch {
    fn new() -> Self {
        Self {
            clock: super::budget::thread_cpu,
            limit: None,
            started: None,
            overran: false,
        }
    }

    fn begin(&mut self) {
        if self.limit.is_some() {
            self.started = (self.clock)();
        }
    }

    /// Whether the call that just ended is the first to run past the limit.
    fn end(&mut self) -> Option<Duration> {
        let limit = self.limit?;
        let started = self.started.take()?;
        let elapsed = (self.clock)()?.saturating_sub(started);
        if elapsed <= limit || self.overran {
            return None;
        }
        self.overran = true;
        Some(limit)
    }
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            loading: true,
            media: Default::default(),
            config: ConfigBuilder::default(),
            actions: Vec::new(),
            call_actions: Vec::new(),
            call_base: 0,
            next_call_base: 0,
            mappings: BTreeMap::new(),
            key_callbacks: Vec::new(),
            events: Events::default(),
            keymap_handle: None,
            view: ScriptView::default(),
            pending_actions: Vec::new(),
            exec: ExecManager::new(),
            pending_exec: Vec::new(),
            call: None,
            call_depth: 0,
            pending_scroll: None,
            callback_errors: Vec::new(),
            overrun: OverrunWatch::new(),
            async_origins: AsyncOrigins::default(),
        }
    }

    pub(super) fn set_overrun_limit(&mut self, limit: Option<Duration>) {
        self.overrun.limit = limit;
    }

    #[cfg(test)]
    pub(super) fn set_overrun_clock(&mut self, clock: super::budget::Clock) {
        self.overrun.clock = clock;
    }

    #[cfg(test)]
    pub(super) fn overrun_limit(&self) -> Option<Duration> {
        self.overrun.limit
    }

    /// Whether a callback ran past `script.timeLimit` since the last check.
    pub(super) fn take_overran(&mut self) -> bool {
        std::mem::take(&mut self.overrun.overran)
    }

    pub(super) fn finish_loading(&mut self) {
        self.loading = false;
        let pending = std::mem::take(&mut self.pending_exec);
        for (request, completer) in pending {
            self.exec.submit(request, completer);
        }
    }

    pub(super) fn queue_action(&mut self, action: Action) -> Result<(), String> {
        if self.pending_actions.len() >= MAX_CALL_ACTIONS {
            return Err("too many run actions (limit 1024)".into());
        }
        self.pending_actions.push(action);
        Ok(())
    }

    pub(super) fn take_pending_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.pending_actions)
    }

    pub(super) fn take_pending_scroll(&mut self) -> Option<String> {
        self.pending_scroll.take()
    }

    pub(super) fn clear_pending_scroll(&mut self) {
        self.pending_scroll = None;
    }

    pub(super) fn take_callback_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.callback_errors)
    }

    pub(super) fn record_callback_error(&mut self, message: String) {
        if self.callback_errors.len() < MAX_CALLBACK_ERRORS {
            self.callback_errors.push(message);
        }
    }

    pub(super) fn begin_callback(&mut self) {
        if self.call_depth == 0 {
            self.overrun.begin();
            self.call_actions.clear();
            self.call_base = self.next_call_base.max(self.actions.len());
            self.call = Some(CallBudget {
                actions: 0,
                string_bytes: 0,
            });
        }
        self.call_depth += 1;
    }

    pub(super) fn end_callback(&mut self) {
        let Some(depth) = self.call_depth.checked_sub(1) else {
            return;
        };
        self.call_depth = depth;
        if depth == 0 && self.call.take().is_some() {
            self.next_call_base = self.call_base + self.call_actions.len();
            self.call_actions.clear();
        }
        if depth == 0
            && let Some(limit) = self.overrun.end()
        {
            self.record_callback_error(format!(
                "a callback ran longer than script.timeLimit ({} ms); the configuration is reloaded",
                limit.as_millis()
            ));
        }
    }

    fn remove_registration(&mut self, id: u64) {
        for list in [
            &mut self.events.command_finished,
            &mut self.events.user_var_changed,
            &mut self.events.tabs_changed,
            &mut self.events.focus_changed,
        ] {
            list.retain(|registration| registration.id != id);
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.exec.close();
    }
}

type NativeFn = fn(&mut HostCtx<'_>, &Rc<RefCell<State>>, DirectArgs<'_>) -> Result<Val, String>;

fn add_native(
    ctx: &mut HostCtx<'_>,
    object: Val,
    name: &str,
    state: &Rc<RefCell<State>>,
    function: NativeFn,
) {
    let state = Rc::clone(state);
    let func = ctx.new_local_fn(name, move |ctx, args| match function(ctx, &state, args) {
        Ok(value) => Ok(value),
        Err(message) => Err(ctx.error(&message)),
    });
    ctx.obj_set_str(object, name, func);
}

fn add_action<F>(
    ctx: &mut HostCtx<'_>,
    object: Val,
    name: &'static str,
    state: &Rc<RefCell<State>>,
    factory: F,
) where
    F: Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Action, String> + 'static,
{
    let state = Rc::clone(state);
    let func = ctx.new_local_fn(name, move |ctx, args| {
        let action = match factory(ctx, args) {
            Ok(action) => action,
            Err(message) => return Err(ctx.error(&message)),
        };
        let id = match push_action(&state, action) {
            Ok(id) => id,
            Err(message) => return Err(ctx.error(&message)),
        };
        Ok(action_val(ctx, id))
    });
    ctx.obj_set_str(object, name, func);
}

fn action_string_bytes(action: &Action) -> usize {
    fn launch_bytes(command: &LaunchCommand) -> usize {
        command
            .args
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(command.label.as_ref().map_or(0, String::len))
            .saturating_add(
                command
                    .cwd
                    .as_ref()
                    .map_or(0, |path| path.to_string_lossy().len()),
            )
    }
    match action {
        Action::SendString(text) => text.len(),
        Action::SpawnCommandInNewTab(command) | Action::SpawnCommandInNewWindow(command) => {
            launch_bytes(command)
        }
        Action::SpawnSshInNewTab(launch) | Action::SpawnSshInNewWindow(launch) => {
            launch.host.as_str().len()
        }
        Action::ActivateKeyTable(setting) => setting.name.len(),
        Action::SetCursorColor { color: Some(color) } => color.len(),
        _ => 0,
    }
}

fn check_call_budget(call: &mut CallBudget, action: &Action) -> Result<(), String> {
    if call.actions >= MAX_CALL_ACTIONS {
        return Err(format!(
            "too many actions in one callback (limit {MAX_CALL_ACTIONS})"
        ));
    }
    let bytes = action_string_bytes(action);
    if call.string_bytes.saturating_add(bytes) > MAX_CALL_STRING_BYTES {
        return Err("callback actions contain too much text".to_owned());
    }
    call.actions += 1;
    call.string_bytes += bytes;
    Ok(())
}

fn push_action(state: &Rc<RefCell<State>>, action: Action) -> Result<usize, String> {
    let mut state = state.borrow_mut();
    if let Some(call) = state.call.as_mut() {
        check_call_budget(call, &action)?;
    }
    if state.call.is_some() {
        let id = state.call_base + state.call_actions.len();
        state.call_actions.push(action);
        return Ok(id);
    }
    if !state.loading {
        return Err("actions can only be created during a configuration callback".to_owned());
    }
    if state.actions.len() >= MAX_PERSISTENT_ACTIONS {
        return Err(format!(
            "too many configuration actions (limit {MAX_PERSISTENT_ACTIONS})"
        ));
    }
    let id = state.actions.len();
    state.actions.push(action);
    Ok(id)
}

fn action_val(ctx: &mut HostCtx<'_>, id: usize) -> Val {
    let object = ctx.new_object(1);
    ctx.obj_set_str(object, ACTION_KEY, Val::from(id as i64));
    object
}

fn action_id(data: &rune_psychoscript::Data) -> Option<usize> {
    let rune_psychoscript::Data::Map(map) = data else {
        return None;
    };
    let id = map.get(ACTION_KEY)?.as_i64()?;
    usize::try_from(id).ok()
}

fn lookup_action(state: &State, id: usize) -> Result<Action, String> {
    if let Some(action) = state.actions.get(id) {
        return Ok(action.clone());
    }
    if state.call.is_some() {
        if let Some(action) = id
            .checked_sub(state.call_base)
            .and_then(|offset| state.call_actions.get(offset))
        {
            return Ok(action.clone());
        }
        if id >= state.actions.len() && id < state.call_base {
            return Err("expired action".to_owned());
        }
    } else if id >= state.actions.len() && id < state.next_call_base {
        return Err("expired action".to_owned());
    }
    Err("expected a laztty action".to_owned())
}

fn decode_action_val(
    ctx: &HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    value: Val,
) -> Result<(usize, Action), String> {
    if !ctx.is_plain_object(value) {
        return Err("expected a laztty action".into());
    }
    let Some(id_val) = ctx.obj_get_str(value, ACTION_KEY) else {
        return Err(format!(
            "expected a laztty action, got {}",
            ctx.format_val(value)
        ));
    };
    let Some(id) = id_val.as_i64().and_then(|id| usize::try_from(id).ok()) else {
        return Err(format!(
            "expected a laztty action, got {}",
            ctx.format_val(value)
        ));
    };
    let action = lookup_action(&state.borrow(), id)?;
    Ok((id, action))
}

fn no_arg(args: DirectArgs<'_>, name: &str, action: Action) -> Result<Action, String> {
    if !args.is_empty() {
        return Err(format!("{name} expects no arguments"));
    }
    Ok(action)
}

fn optional_arg(args: DirectArgs<'_>, name: &str) -> Result<Val, String> {
    if args.len() > 1 {
        return Err(format!("{name} expects at most one argument"));
    }
    Ok(args.get(0))
}

fn require_string(ctx: &HostCtx<'_>, value: Val, name: &str) -> Result<String, String> {
    ctx.as_str(value)
        .ok_or_else(|| format!("{name} expects a string, got {}", ctx.type_name(value)))
}

fn require_integer(ctx: &HostCtx<'_>, value: Val, name: &str) -> Result<i64, String> {
    value
        .as_i64()
        .ok_or_else(|| format!("{name} expects an integer, got {}", ctx.type_name(value)))
}

fn direction(ctx: &HostCtx<'_>, value: Val) -> Result<Direction, String> {
    let Some(text) = ctx.as_str(value) else {
        return Err("invalid pane direction".into());
    };
    match text.as_str() {
        "left" => Ok(Direction::Left),
        "right" => Ok(Direction::Right),
        "up" => Ok(Direction::Above),
        "down" => Ok(Direction::Below),
        _ => Err("invalid pane direction".into()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct LaunchOptions {
    args: Option<Vec<String>>,
    cwd: Option<String>,
    label: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct SshOptions {
    ssh: Option<String>,
}

fn option_command(ctx: &mut HostCtx<'_>, value: Val, path: &str) -> Result<LaunchCommand, String> {
    let options: LaunchOptions = options::decode_action_arg(ctx, value, path)?;
    let args = options
        .args
        .ok_or_else(|| format!("{path}.args is required"))?;
    if args.first().is_none_or(|arg| arg.trim().is_empty()) {
        return Err("launch command must include an executable".into());
    }
    Ok(LaunchCommand {
        label: options.label,
        args,
        cwd: options.cwd.map(PathBuf::from),
    })
}

fn option_ssh(ctx: &mut HostCtx<'_>, value: Val, path: &str) -> Result<SshHost, String> {
    let options: SshOptions = options::decode_action_arg(ctx, value, path)?;
    let host = options
        .ssh
        .ok_or_else(|| format!("{path}.ssh is required"))?;
    SshHost::try_from(host).map_err(|error| format!("{path}: {error}"))
}

fn new_tab_or_window(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    name: &str,
    tab: bool,
) -> Result<Action, String> {
    let value = optional_arg(args, name)?;
    if value.is_undefined() {
        return Ok(if tab {
            Action::SpawnTab
        } else {
            Action::SpawnWindow
        });
    }
    if !ctx.is_plain_object(value) {
        return Err(format!("{name}: expected a launch command or SSH target"));
    }
    if ctx.obj_get_str(value, "ssh").is_some() {
        let host = option_ssh(ctx, value, name)?;
        return Ok(if tab {
            Action::SpawnSshInNewTab(SshLaunch { host })
        } else {
            Action::SpawnSshInNewWindow(SshLaunch { host })
        });
    }
    let command = option_command(ctx, value, name)?;
    Ok(if tab {
        Action::SpawnCommandInNewTab(command)
    } else {
        Action::SpawnCommandInNewWindow(command)
    })
}

fn new_tab(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    new_tab_or_window(ctx, args, "newTab", true)
}

fn new_window(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    new_tab_or_window(ctx, args, "newWindow", false)
}

fn split_pane(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 1 {
        return Err("splitPane expects a direction".into());
    }
    Ok(Action::SplitPane(direction(ctx, args.get(0))?))
}

fn focus_pane(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 1 {
        return Err("focusPane expects a direction".into());
    }
    Ok(Action::ActivatePaneDirection(direction(ctx, args.get(0))?))
}

fn resize_pane(ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 2 {
        return Err("resizePane expects direction and cell count".into());
    }
    let dir = direction(ctx, args.get(0))?;
    let cells = require_integer(ctx, args.get(1), "resizePane")?;
    if !(1..=i64::from(u16::MAX)).contains(&cells) {
        return Err("expected positive cell count".into());
    }
    let cells = u16::try_from(cells).map_err(|_| "expected positive cell count".to_owned())?;
    Ok(Action::AdjustPaneSize(dir, cells))
}

fn resize_sidebar(_ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    let error = "resizeSidebar expects a non-zero column count between -32768 and 32767";
    if args.len() != 1 {
        return Err(error.into());
    }
    let Some(columns) = args.get(0).as_i64() else {
        return Err(error.into());
    };
    if columns == 0 || !(-32768..=32767).contains(&columns) {
        return Err(error.into());
    }
    Ok(Action::AdjustSidebarWidth(columns as i16))
}

fn activate_tab_relative(ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 1 {
        return Err("activateTabRelative expects an offset".into());
    }
    let offset = require_integer(ctx, args.get(0), "activateTabRelative")?;
    let offset = i32::try_from(offset)
        .map_err(|_| "activateTabRelative offset is out of range".to_owned())?;
    Ok(Action::ActivateTabRelative(offset))
}

fn activate_tab(ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 1 {
        return Err("activateTab expects an index".into());
    }
    let index = require_integer(ctx, args.get(0), "activateTab")?;
    let index =
        isize::try_from(index).map_err(|_| "activateTab index is out of range".to_owned())?;
    Ok(Action::ActivateTab(index))
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct CloseOptions {
    confirm: Option<bool>,
}

fn parse_close_confirm(ctx: &mut HostCtx<'_>, value: Val, name: &str) -> Result<bool, String> {
    if value.is_undefined() {
        return Ok(true);
    }
    if !ctx.is_plain_object(value) {
        return Err(format!("{name}: expected close options"));
    }
    let options: CloseOptions = options::decode_action_arg(ctx, value, name)?;
    Ok(options.confirm.unwrap_or(true))
}

fn close_action(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    name: &str,
    tab: bool,
) -> Result<Action, String> {
    let value = optional_arg(args, name)?;
    let confirm = parse_close_confirm(ctx, value, name)?;
    Ok(if tab {
        Action::CloseCurrentTab(confirm)
    } else {
        Action::CloseCurrentPane(confirm)
    })
}

fn scroll_action(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    name: &str,
    make: fn(i16) -> Action,
) -> Result<Action, String> {
    if args.len() != 1 {
        return Err(format!("{name} expects one integer"));
    }
    let value = require_integer(ctx, args.get(0), name)?;
    if !(-32768..=32767).contains(&value) {
        return Err(format!(
            "{name} expects an integer between -32768 and 32767"
        ));
    }
    Ok(make(value as i16))
}

fn send_text(ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    if args.len() != 1 {
        return Err("sendText expects a string".into());
    }
    Ok(Action::SendString(require_string(
        ctx,
        args.get(0),
        "sendText",
    )?))
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct KeyTableOptions {
    one_shot: Option<bool>,
}

fn activate_key_table(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    name: &str,
) -> Result<Action, String> {
    if args.is_empty() || args.len() > 2 {
        return Err(format!("{name} expects a key table name and options"));
    }
    let table = require_string(ctx, args.get(0), name)?;
    let options = args.get(1);
    let one_shot = if options.is_undefined() {
        true
    } else {
        let options: KeyTableOptions = options::decode_action_arg(ctx, options, name)?;
        options.one_shot.unwrap_or(true)
    };
    Ok(Action::ActivateKeyTable(KeyTableActivation {
        name: table,
        one_shot,
    }))
}

fn set_cursor_color(ctx: &HostCtx<'_>, args: DirectArgs<'_>) -> Result<Action, String> {
    let value = optional_arg(args, "setCursorColor")?;
    let color = if value.is_undefined() {
        None
    } else {
        Some(require_string(ctx, value, "setCursorColor")?)
    };
    Ok(Action::SetCursorColor { color })
}

fn register_actions(ctx: &mut HostCtx<'_>, object: Val, state: &Rc<RefCell<State>>) {
    type SimpleAction = (&'static str, fn() -> Action);
    let simple: [SimpleAction; 21] = [
        ("showLauncher", || Action::ShowLauncher),
        ("search", || Action::Search),
        ("clearScrollback", || Action::ClearScrollback),
        ("copyMode", || Action::ActivateCopyMode),
        ("copy", || Action::CopyTo),
        ("paste", || Action::PasteFrom),
        ("copyOrInterrupt", || Action::CopyOrInterrupt),
        ("commandPalette", || Action::ActivateCommandPalette),
        ("popKeyTable", || Action::PopKeyTable),
        ("reloadConfig", || Action::ReloadConfiguration),
        ("releaseWebviewFocus", || Action::ReleaseWebViewFocus),
        ("minimizeWindow", || Action::MinimizeWindow),
        ("toggleMaximizeWindow", || Action::ToggleMaximizeWindow),
        ("toggleFullScreen", || Action::ToggleFullScreen),
        ("openSidebar", || Action::SetSidebarOpen(Some(true))),
        ("closeSidebar", || Action::SetSidebarOpen(Some(false))),
        ("toggleSidebar", || Action::SetSidebarOpen(None)),
        ("toggleBackdrop", || Action::ToggleBackdrop),
        ("increaseFontSize", || Action::IncreaseFontSize),
        ("decreaseFontSize", || Action::DecreaseFontSize),
        ("resetFontSize", || Action::ResetFontSize),
    ];
    for (name, make) in simple {
        add_action(ctx, object, name, state, move |_, args| {
            no_arg(args, name, make())
        });
    }
    add_action(ctx, object, "newTab", state, new_tab);
    add_action(ctx, object, "newWindow", state, new_window);
    add_action(ctx, object, "splitPane", state, split_pane);
    add_action(ctx, object, "focusPane", state, focus_pane);
    add_action(ctx, object, "resizePane", state, |ctx, args| {
        resize_pane(ctx, args)
    });
    add_action(ctx, object, "resizeSidebar", state, |ctx, args| {
        resize_sidebar(ctx, args)
    });
    add_action(ctx, object, "activateTabRelative", state, |ctx, args| {
        activate_tab_relative(ctx, args)
    });
    add_action(ctx, object, "activateTab", state, |ctx, args| {
        activate_tab(ctx, args)
    });
    add_action(ctx, object, "closePane", state, |ctx, args| {
        close_action(ctx, args, "closePane", false)
    });
    add_action(ctx, object, "closeTab", state, |ctx, args| {
        close_action(ctx, args, "closeTab", true)
    });
    add_action(ctx, object, "scrollPrompts", state, |ctx, args| {
        scroll_action(ctx, args, "scrollPrompts", Action::ScrollByPrompt)
    });
    add_action(ctx, object, "scrollPages", state, |ctx, args| {
        scroll_action(ctx, args, "scrollPages", Action::ScrollByPage)
    });
    add_action(ctx, object, "scrollLines", state, |ctx, args| {
        scroll_action(ctx, args, "scrollLines", Action::ScrollByLine)
    });
    add_action(ctx, object, "sendText", state, |ctx, args| {
        send_text(ctx, args)
    });
    add_action(ctx, object, "activateKeyTable", state, |ctx, args| {
        activate_key_table(ctx, args, "activateKeyTable")
    });
    add_action(ctx, object, "setCursorColor", state, |ctx, args| {
        set_cursor_color(ctx, args)
    });
}

fn native_config(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !state.borrow().loading {
        return Err("config must be called while loading the configuration".into());
    }
    if args.len() != 1 {
        return Err("config expects an options object".into());
    }
    let (data, callbacks) = options::read_config_arg(ctx, args.get(0))?;
    state
        .borrow_mut()
        .config
        .apply(&data, "config", callbacks)
        .map_err(|error| format!("{error:#}"))?;
    Ok(Val::UNDEFINED)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct KeymapOptions {
    desc: Option<String>,
    unique: Option<bool>,
    nowait: Option<bool>,
}

fn keymap_options(ctx: &mut HostCtx<'_>, value: Val) -> Result<KeymapOptions, String> {
    if value.is_undefined() {
        return Ok(KeymapOptions::default());
    }
    if !ctx.is_plain_object(value) {
        return Err("keymap options must be an object".into());
    }
    options::decode_action_arg(ctx, value, "keymap options")
}

const MAX_MODES: usize = 64;

fn parse_modes(ctx: &HostCtx<'_>, value: Val) -> Result<Vec<String>, String> {
    let names = if let Some(name) = ctx.as_str(value) {
        vec![name]
    } else if ctx.is_array(value) {
        let len = ctx.array_len(value).unwrap_or(0);
        if len == 0 {
            return Err("expected a mode or list of modes".into());
        }
        if len > MAX_MODES {
            return Err(format!("too many modes (limit {MAX_MODES})"));
        }
        let mut names = Vec::with_capacity(len);
        for index in 0..len {
            let item = ctx.array_get(value, index).unwrap_or(Val::UNDEFINED);
            let Some(name) = ctx.as_str(item) else {
                return Err("invalid mode list".into());
            };
            names.push(name);
        }
        names
    } else {
        return Err("expected a mode or list of modes".into());
    };
    let mut modes = Vec::with_capacity(names.len());
    for name in names {
        if matches!(name.as_str(), "i" | "v" | "x" | "s" | "o" | "t" | "c") {
            return Err(format!("unsupported mode: {name}"));
        }
        if !name.is_empty() && name.chars().all(char::is_whitespace) {
            return Err(format!("unsupported mode: {name}"));
        }
        modes.push(if name.is_empty() { "n".into() } else { name });
    }
    Ok(modes)
}

fn read_leader(ctx: &HostCtx<'_>, state: &Rc<RefCell<State>>) -> Result<Chord, String> {
    let Some(handle) = state.borrow().keymap_handle else {
        return Err("keymap.leader is unavailable".into());
    };
    let object = ctx.get_val(handle);
    let Some(value) = ctx.obj_get_str(object, "leader") else {
        return Err("keymap.leader must be a string".into());
    };
    let Some(text) = ctx.as_str(value) else {
        return Err("keymap.leader must be a string".into());
    };
    let sequence = keys::parse_sequence(&text, None).map_err(|error| error.to_string())?;
    if sequence.len() != 1 {
        return Err("mapleader must be one key".into());
    }
    Ok(sequence.into_iter().next().expect("one key").clone())
}

fn keys_id(keys: &[Chord]) -> String {
    let mut id = String::new();
    for (key, mask) in keys {
        id.push_str(&format!("{mask}:{}:{key}", key.len()));
    }
    id
}

fn native_keymap_set(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !state.borrow().loading {
        return Err("keymap.set must be called while loading the configuration".into());
    }
    if args.len() > 4 {
        return Err("keymap.set expects at most four arguments".into());
    }
    let modes = parse_modes(ctx, args.get(0))?;
    let lhs_value = args.get(1);
    let Some(lhs) = ctx.as_str(lhs_value) else {
        return Err("expected a non-empty key sequence".into());
    };
    let rhs_value = args.get(2);
    let opts = keymap_options(ctx, args.get(3))?;
    let leader = read_leader(ctx, state)?;
    let key_sequence =
        keys::parse_sequence(&lhs, Some(&leader)).map_err(|error| error.to_string())?;
    let id = keys_id(&key_sequence);
    if opts.unique.unwrap_or(false) {
        let state_ref = state.borrow();
        for mode in &modes {
            if state_ref
                .mappings
                .get(mode)
                .is_some_and(|table| table.contains_key(&id))
            {
                return Err(format!("duplicate key mapping: {lhs}"));
            }
        }
    }
    let (action, stored_rhs) = if ctx.is_fn(rhs_value) {
        let Some(func) = JsFn::pin(ctx, rhs_value) else {
            return Err("expected an action, key function or key string".into());
        };
        let mut state_mut = state.borrow_mut();
        let index = state_mut.key_callbacks.len();
        state_mut.key_callbacks.push(func);
        (Action::KeyCallback(index), StoredRhs::Handler(index))
    } else if let Some(text) = ctx.as_str(rhs_value) {
        let output = if text.is_empty() {
            String::new()
        } else {
            let sequence = keys::parse_sequence(&text, None).map_err(|error| error.to_string())?;
            keys::sequence_bytes(&sequence).map_err(|error| error.to_string())?
        };
        (Action::SendString(output), StoredRhs::String(text))
    } else if ctx.is_plain_object(rhs_value) {
        let (_id, action) = decode_action_val(ctx, state, rhs_value)?;
        let handle = ctx.pin_val(rhs_value);
        (action, StoredRhs::Action(handle))
    } else {
        return Err("expected an action, key function or key string".into());
    };
    let binding = StoredBinding {
        keys: key_sequence,
        lhs,
        action,
        desc: opts.desc,
        nowait: opts.nowait.unwrap_or(false),
        rhs: stored_rhs,
    };
    let mut state_mut = state.borrow_mut();
    for mode in modes {
        state_mut
            .mappings
            .entry(mode)
            .or_default()
            .insert(id.clone(), binding.clone());
    }
    Ok(Val::UNDEFINED)
}

fn native_keymap_del(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !state.borrow().loading {
        return Err("keymap.del must be called while loading the configuration".into());
    }
    if args.len() > 2 {
        return Err("keymap.del expects at most two arguments".into());
    }
    let modes = parse_modes(ctx, args.get(0))?;
    let lhs_value = args.get(1);
    let Some(lhs) = ctx.as_str(lhs_value) else {
        return Err("expected a non-empty key sequence".into());
    };
    let leader = read_leader(ctx, state)?;
    let key_sequence =
        keys::parse_sequence(&lhs, Some(&leader)).map_err(|error| error.to_string())?;
    let id = keys_id(&key_sequence);
    {
        let state_ref = state.borrow();
        for mode in &modes {
            if !state_ref
                .mappings
                .get(mode)
                .is_some_and(|table| table.contains_key(&id))
            {
                return Err(format!("no such key mapping: {lhs}"));
            }
        }
    }
    let mut state_mut = state.borrow_mut();
    for mode in modes {
        if let Some(table) = state_mut.mappings.get_mut(&mode) {
            table.remove(&id);
        }
    }
    Ok(Val::UNDEFINED)
}

struct ListEntry {
    mode: String,
    lhs: String,
    rhs: StoredRhs,
    desc: Option<String>,
    nowait: bool,
    handler: Option<rune_psychoscript::FnHandle>,
}

fn native_keymap_list(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if args.len() > 1 {
        return Err("keymap.list expects at most one argument".into());
    }
    let selected = if args.get(0).is_undefined() {
        None
    } else {
        Some(parse_modes(ctx, args.get(0))?)
    };
    let entries = {
        let state_ref = state.borrow();
        let mut entries = Vec::new();
        for (mode, table) in &state_ref.mappings {
            if selected.as_ref().is_some_and(|modes| !modes.contains(mode)) {
                continue;
            }
            for binding in table.values() {
                let handler = match binding.rhs {
                    StoredRhs::Handler(index) => {
                        state_ref.key_callbacks.get(index).map(JsFn::handle)
                    }
                    _ => None,
                };
                entries.push(ListEntry {
                    mode: mode.clone(),
                    lhs: binding.lhs.clone(),
                    rhs: binding.rhs.clone(),
                    desc: binding.desc.clone(),
                    nowait: binding.nowait,
                    handler,
                });
            }
        }
        entries
    };
    let array = ctx.new_array(entries.len());
    for entry in entries {
        let object = ctx.new_object(5);
        let mode = ctx.new_str(&entry.mode);
        ctx.obj_set_str(object, "mode", mode);
        let lhs = ctx.new_str(&entry.lhs);
        ctx.obj_set_str(object, "lhs", lhs);
        let rhs = match entry.rhs {
            StoredRhs::Action(handle) => ctx.get_val(handle),
            StoredRhs::String(text) => ctx.new_str(&text),
            StoredRhs::Handler(_) => {
                let handle = entry.handler.expect("handler index");
                ctx.get_fn(handle)
            }
        };
        ctx.obj_set_str(object, "rhs", rhs);
        if let Some(desc) = entry.desc {
            let desc = ctx.new_str(&desc);
            ctx.obj_set_str(object, "desc", desc);
        }
        if entry.nowait {
            ctx.obj_set_str(object, "nowait", Val::bool(true));
        }
        ctx.array_push(array, object);
    }
    Ok(array)
}

fn set_integer(ctx: &mut HostCtx<'_>, object: Val, name: &str, value: i64) {
    ctx.obj_set_str(object, name, Val::from(value));
}

pub(super) fn tab_object(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    tab: &ScriptTab,
) -> Val {
    let object = ctx.new_object(12);
    set_integer(ctx, object, "id", tab.id as i64);
    set_integer(ctx, object, "index", tab.index as i64);
    ctx.obj_set_str(object, "active", Val::bool(tab.active));
    let title = ctx.new_str(&tab.title);
    ctx.obj_set_str(object, "title", title);
    let cwd = ctx.new_str(&tab.cwd);
    ctx.obj_set_str(object, "cwd", cwd);
    let program = ctx.new_str(&tab.program);
    ctx.obj_set_str(object, "program", program);
    if let Some(host) = &tab.ssh_host {
        let value = ctx.new_str(host);
        ctx.obj_set_str(object, "sshHost", value);
    }
    if let Some(status) = &tab.status {
        let value = ctx.new_str(status);
        ctx.obj_set_str(object, "status", value);
    }
    if let Some(progress) = &tab.progress {
        let value = ctx.new_object(2);
        let state_value = ctx.new_str(progress.state);
        ctx.obj_set_str(value, "state", state_value);
        if let Some(percent) = progress.percent {
            set_integer(ctx, value, "percent", i64::from(percent));
        }
        ctx.obj_set_str(object, "progress", value);
    }
    let tab_id = tab.id;
    let activate_state = Rc::clone(state);
    let activate = ctx.new_local_fn("activate", move |ctx, args| {
        if !args.is_empty() {
            return Err(ctx.type_error("activate expects no arguments"));
        }
        let mut state = activate_state.borrow_mut();
        if state.loading {
            return Err(ctx.error("tab.activate cannot be called while loading the configuration"));
        }
        state
            .queue_action(Action::ActivateTabById(tab_id))
            .map_err(|message| ctx.error(&message))?;
        Ok(Val::UNDEFINED)
    });
    ctx.obj_set_str(object, "activate", activate);
    let close_state = Rc::clone(state);
    let close = ctx.new_local_fn("close", move |ctx, args| {
        let confirm = match parse_close_confirm(ctx, args.get(0), "close") {
            Ok(confirm) => confirm,
            Err(message) => return Err(ctx.error(&message)),
        };
        let mut state = close_state.borrow_mut();
        if state.loading {
            return Err(ctx.error("tab.close cannot be called while loading the configuration"));
        }
        state
            .queue_action(Action::CloseTabById {
                id: tab_id,
                confirm,
            })
            .map_err(|message| ctx.error(&message))?;
        Ok(Val::UNDEFINED)
    });
    ctx.obj_set_str(object, "close", close);
    object
}

fn pane_object(ctx: &mut HostCtx<'_>, pane: &ScriptPane) -> Val {
    let object = ctx.new_object(6);
    set_integer(ctx, object, "id", pane.id as i64);
    let title = ctx.new_str(&pane.title);
    ctx.obj_set_str(object, "title", title);
    let cwd = ctx.new_str(&pane.cwd);
    ctx.obj_set_str(object, "cwd", cwd);
    let program = ctx.new_str(&pane.program);
    ctx.obj_set_str(object, "program", program);
    if let Some(host) = &pane.ssh_host {
        let value = ctx.new_str(host);
        ctx.obj_set_str(object, "sshHost", value);
    }
    let vars = ctx.new_object(pane.user_vars.len());
    for (name, value) in &pane.user_vars {
        let text = ctx.new_str(value);
        ctx.obj_set_str(vars, name, text);
    }
    ctx.obj_set_str(object, "userVars", vars);
    object
}

fn native_tabs_list(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !args.is_empty() {
        return Err("tabs.list expects no arguments".into());
    }
    let tabs = state.borrow().view.tabs.clone();
    let array = ctx.new_array(tabs.len());
    for tab in &tabs {
        let object = tab_object(ctx, state, tab);
        ctx.array_push(array, object);
    }
    Ok(array)
}

fn native_tabs_active(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !args.is_empty() {
        return Err("tabs.active expects no arguments".into());
    }
    let active = {
        let state_ref = state.borrow();
        state_ref
            .view
            .active_tab
            .and_then(|index| state_ref.view.tabs.get(index).cloned())
    };
    Ok(match active {
        Some(tab) => tab_object(ctx, state, &tab),
        None => Val::UNDEFINED,
    })
}

fn native_panes_active(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !args.is_empty() {
        return Err("panes.active expects no arguments".into());
    }
    let pane = state.borrow().view.active_pane.clone();
    Ok(match pane {
        Some(pane) => pane_object(ctx, &pane),
        None => Val::UNDEFINED,
    })
}

fn native_session_name(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    _: DirectArgs<'_>,
) -> Result<Val, String> {
    let name = state.borrow().view.session_name.clone();
    Ok(ctx.new_str(&name))
}

fn native_window_focused(
    _: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    _: DirectArgs<'_>,
) -> Result<Val, String> {
    Ok(Val::bool(state.borrow().view.focused))
}

fn native_window_cols(
    _: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    _: DirectArgs<'_>,
) -> Result<Val, String> {
    Ok(Val::num(f64::from(state.borrow().view.cols)))
}

fn native_window_rows(
    _: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    _: DirectArgs<'_>,
) -> Result<Val, String> {
    Ok(Val::num(f64::from(state.borrow().view.rows)))
}

fn native_run(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if args.len() != 1 {
        return Err("run expects one laztty action".into());
    }
    if state.borrow().loading {
        return Err("run cannot be called while loading the configuration".into());
    }
    let (_id, action) = decode_action_val(ctx, state, args.get(0))?;
    state.borrow_mut().queue_action(action)?;
    Ok(Val::UNDEFINED)
}

fn parse_exec_command(ctx: &HostCtx<'_>, value: Val) -> Result<Vec<String>, String> {
    if !ctx.is_array(value) {
        return Err("exec expects an array of command arguments".into());
    }
    let len = ctx.array_len(value).unwrap_or(0);
    if len == 0 || len > 1024 {
        return Err("exec command must contain between 1 and 1024 arguments".into());
    }
    let mut command = Vec::with_capacity(len);
    let mut bytes = 0usize;
    for index in 0..len {
        let item = ctx.array_get(value, index).unwrap_or(Val::UNDEFINED);
        let Some(text) = ctx.as_str(item) else {
            return Err("exec command arguments must be strings".into());
        };
        bytes = bytes.saturating_add(text.len());
        if bytes > 1024 * 1024 {
            return Err("exec command is too long".into());
        }
        command.push(text);
    }
    if command[0].trim().is_empty() {
        return Err("exec command must include an executable".into());
    }
    Ok(command)
}

struct ExecOptionsParsed {
    cwd: Option<String>,
    env: Vec<(String, String)>,
    stdin: Option<String>,
    timeout: Duration,
}

struct ExecOptionValues {
    cwd: Option<String>,
    env: Vec<(String, String)>,
    stdin: Option<String>,
    timeout: i64,
}

impl ExecOptionValues {
    fn new() -> Self {
        Self {
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout: 10_000,
        }
    }

    fn apply(&mut self, ctx: &HostCtx<'_>, name: &str, item: Val) -> Result<(), String> {
        match name {
            "cwd" => self.set_cwd(ctx, item),
            "stdin" => self.set_stdin(ctx, item),
            "timeout" => self.set_timeout(item),
            "env" => self.set_env(ctx, item),
            _ => Err(format!("unknown exec option: {name}")),
        }
    }

    fn set_cwd(&mut self, ctx: &HostCtx<'_>, item: Val) -> Result<(), String> {
        let text = ctx
            .as_str(item)
            .ok_or_else(|| "exec cwd must be a string".to_owned())?;
        self.cwd = Some(text);
        Ok(())
    }

    fn set_stdin(&mut self, ctx: &HostCtx<'_>, item: Val) -> Result<(), String> {
        let text = ctx
            .as_str(item)
            .ok_or_else(|| "exec stdin must be a string".to_owned())?;
        if text.len() > 1024 * 1024 {
            return Err("exec stdin exceeds 1 MiB".to_owned());
        }
        self.stdin = Some(text);
        Ok(())
    }

    fn set_timeout(&mut self, item: Val) -> Result<(), String> {
        let timeout = item
            .as_i64()
            .filter(|value| *value >= 1)
            .ok_or_else(|| "exec timeout must be a positive integer".to_owned())?;
        self.timeout = timeout;
        Ok(())
    }

    fn set_env(&mut self, ctx: &HostCtx<'_>, item: Val) -> Result<(), String> {
        if !ctx.is_plain_object(item) {
            return Err("exec env must be an object of strings".to_owned());
        }
        let mut bad = None;
        ctx.obj_for_each(item, |key, val| {
            if bad.is_some() {
                return;
            }
            match ctx.as_str(val) {
                Some(text) => self.env.push((key.to_owned(), text)),
                None => bad = Some("exec env values must be strings".to_owned()),
            }
        });
        if self.env.len() > 256 {
            return Err("exec env exceeds 256 variables".to_owned());
        }
        bad.map_or(Ok(()), Err)
    }

    fn finish(self) -> Result<ExecOptionsParsed, String> {
        let timeout =
            u64::try_from(self.timeout).map_err(|_| "exec timeout is out of range".to_owned())?;
        Ok(ExecOptionsParsed {
            cwd: self.cwd,
            env: self.env,
            stdin: self.stdin,
            timeout: Duration::from_millis(timeout),
        })
    }
}

fn parse_exec_options(ctx: &HostCtx<'_>, value: Val) -> Result<ExecOptionsParsed, String> {
    if value.is_undefined() {
        return ExecOptionValues::new().finish();
    }
    if !ctx.is_plain_object(value) {
        return Err("exec options must be an object".into());
    }
    let mut options = ExecOptionValues::new();
    let mut error = None;
    ctx.obj_for_each(value, |name, item| {
        if error.is_some() {
            return;
        }
        if let Err(message) = options.apply(ctx, name, item) {
            error = Some(message);
        }
    });
    if let Some(message) = error {
        return Err(message);
    }
    options.finish()
}

fn parse_exec(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<ExecRequest, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("exec expects a command and optional options".into());
    }
    let command = parse_exec_command(ctx, args.get(0))?;
    let options = parse_exec_options(ctx, args.get(1))?;
    Ok(ExecRequest {
        command,
        cwd: options.cwd,
        env: options.env,
        stdin: options.stdin,
        timeout: options.timeout,
    })
}

fn native_on(
    ctx: &mut HostCtx<'_>,
    state: &Rc<RefCell<State>>,
    args: DirectArgs<'_>,
) -> Result<Val, String> {
    if !state.borrow().loading {
        return Err("on must be called while loading the configuration".into());
    }
    if args.len() > 2 {
        return Err("on expects at most two arguments".into());
    }
    let name = ctx
        .as_str(args.get(0))
        .ok_or_else(|| "on expects an event name".to_owned())?;
    let handler = args.get(1);
    if !ctx.is_fn(handler) {
        return Err("on expects a handler function".into());
    }
    enum Which {
        CommandFinished,
        UserVarChanged,
        TabsChanged,
        FocusChanged,
    }
    let which = match name.as_str() {
        "commandFinished" => Which::CommandFinished,
        "userVarChanged" => Which::UserVarChanged,
        "tabsChanged" => Which::TabsChanged,
        "focusChanged" => Which::FocusChanged,
        _ => return Err(format!("unknown event: {name}")),
    };
    let Some(func) = JsFn::pin(ctx, handler) else {
        return Err("on expects a handler function".into());
    };
    let id = {
        let mut state_mut = state.borrow_mut();
        state_mut.events.next_id += 1;
        let id = state_mut.events.next_id;
        let registration = Registration { id, func };
        match which {
            Which::CommandFinished => state_mut.events.command_finished.push(registration),
            Which::UserVarChanged => state_mut.events.user_var_changed.push(registration),
            Which::TabsChanged => state_mut.events.tabs_changed.push(registration),
            Which::FocusChanged => state_mut.events.focus_changed.push(registration),
        }
        id
    };
    let state = Rc::clone(state);
    let unsubscribe = ctx.new_local_fn("unsubscribe", move |_, _| {
        if let Ok(mut state) = state.try_borrow_mut() {
            state.remove_registration(id);
        }
        Ok(Val::UNDEFINED)
    });
    Ok(unsubscribe)
}

fn install_getters(
    ctx: &mut HostCtx<'_>,
    installer: Val,
    state: &Rc<RefCell<State>>,
    target: Val,
    fields: &[(&str, NativeFn)],
) -> Result<(), JsError> {
    let getters = ctx.new_object(fields.len());
    for &(name, function) in fields {
        let state = Rc::clone(state);
        let getter = ctx.new_local_fn(name, move |ctx, args| {
            if !args.is_empty() {
                return Err(ctx.type_error("property getter expects no arguments"));
            }
            function(ctx, &state, args).map_err(|message| ctx.error(&message))
        });
        ctx.obj_set_str(getters, name, getter);
    }
    ctx.call_fn_val(installer, Val::UNDEFINED, &[target, getters])
        .map_err(|error| JsError::runtime(ctx.format_val(error)))?;
    Ok(())
}

fn install(host: &mut Host<'_>, state: Rc<RefCell<State>>) -> Result<(), JsError> {
    let module = {
        let ctx = host.ctx();
        let module = ctx.new_object(12);
        add_native(ctx, module, "config", &state, native_config);
        add_native(ctx, module, "on", &state, native_on);
        add_native(ctx, module, "run", &state, native_run);
        let run_result_state = Rc::clone(&state);
        let run_result = ctx.new_local_fn("__laztty_run_result", move |ctx, args| {
            if args.len() != 1 {
                return Err(ctx.type_error("action result expects one argument"));
            }
            if run_result_state.borrow().loading {
                return Err(ctx.error("run cannot be called while loading the configuration"));
            }
            let (_id, action) = decode_action_val(ctx, &run_result_state, args.get(0))
                .map_err(|message| ctx.error(&message))?;
            run_result_state
                .borrow_mut()
                .queue_action(action)
                .map_err(|message| ctx.error(&message))?;
            Ok(Val::UNDEFINED)
        });
        ctx.set_global("__laztty_run_result", run_result);
        let scroll_state = Rc::clone(&state);
        let scroll_into_view = ctx.new_local_fn("__laztty_scroll_into_view", move |ctx, args| {
            let Some(key) = ctx.as_str(args.get(0)) else {
                return Err(ctx.error("scroll target must be a key string"));
            };
            scroll_state.borrow_mut().pending_scroll = Some(key);
            Ok(Val::UNDEFINED)
        });
        ctx.set_global("__laztty_scroll_into_view", scroll_into_view);
        let error_state = Rc::clone(&state);
        let callback_error = ctx.new_local_fn("__laztty_callback_error", move |ctx, args| {
            let message = ctx
                .as_str(args.get(0))
                .unwrap_or_else(|| "callback failed".into());
            error_state.borrow_mut().record_callback_error(message);
            Ok(Val::UNDEFINED)
        });
        ctx.set_global("__laztty_callback_error", callback_error);
        let exec_state = Rc::clone(&state);
        let exec = ctx.async_fn("exec", move |ctx, args, done| {
            let request = parse_exec(ctx, args).map_err(|message| ctx.error(&message))?;
            let mut state = exec_state.borrow_mut();
            if state.loading {
                state.pending_exec.push((request, done));
            } else {
                state.exec.submit(request, done);
            }
            Ok(())
        });
        ctx.obj_set_str(module, "exec", exec);
        let action = ctx.new_object(40);
        register_actions(ctx, action, &state);
        ctx.obj_set_str(module, "action", action);
        let keymap = ctx.new_object(4);
        let leader = ctx.new_str("\\");
        ctx.obj_set_str(keymap, "leader", leader);
        ctx.obj_set_str(keymap, "timeout", Val::num(1000.0));
        add_native(ctx, keymap, "set", &state, native_keymap_set);
        add_native(ctx, keymap, "del", &state, native_keymap_del);
        add_native(ctx, keymap, "list", &state, native_keymap_list);
        let handle = ctx.pin_val(keymap);
        state.borrow_mut().keymap_handle = Some(handle);
        ctx.obj_set_str(module, "keymap", keymap);
        let tabs = ctx.new_object(2);
        add_native(ctx, tabs, "list", &state, native_tabs_list);
        add_native(ctx, tabs, "active", &state, native_tabs_active);
        ctx.obj_set_str(module, "tabs", tabs);
        let panes = ctx.new_object(1);
        add_native(ctx, panes, "active", &state, native_panes_active);
        ctx.obj_set_str(module, "panes", panes);
        let session = ctx.new_object(1);
        let window = ctx.new_object(3);
        let installer = ctx
            .eval_module(
                "return (target, getters) => { for (const k in getters) Object.defineProperty(target, k, { enumerable: true, configurable: true, get: getters[k] }); return target; };",
                "laztty_getters",
            )
            .map_err(|error| JsError::runtime(ctx.format_val(error)))?;
        install_getters(
            ctx,
            installer,
            &state,
            session,
            &[("name", native_session_name)],
        )?;
        install_getters(
            ctx,
            installer,
            &state,
            window,
            &[
                ("focused", native_window_focused),
                ("cols", native_window_cols),
                ("rows", native_window_rows),
            ],
        )?;
        ctx.obj_set_str(module, "session", session);
        ctx.obj_set_str(module, "window", window);
        module
    };
    host.register_module("laztty", module);
    Ok(())
}

pub(super) fn install_module(
    host: &mut Host<'_>,
    state: Rc<RefCell<State>>,
) -> Result<(), JsError> {
    install(host, state)
}

pub(super) fn read_keymap_options(
    script: &rune_psychoscript::Script,
    handle: ValHandle,
) -> Result<u32, String> {
    script
        .with_ctx(|ctx| {
            let object = ctx.get_val(handle);
            let leader_value = ctx
                .obj_get_str(object, "leader")
                .ok_or_else(|| "keymap.leader must be a string".to_owned())?;
            let leader_text = ctx
                .as_str(leader_value)
                .ok_or_else(|| "keymap.leader must be a string".to_owned())?;
            let leader =
                keys::parse_sequence(&leader_text, None).map_err(|error| error.to_string())?;
            if leader.len() != 1 {
                return Err("mapleader must be one key".to_owned());
            }
            let timeout_value = ctx
                .obj_get_str(object, "timeout")
                .ok_or_else(|| "invalid timeoutlen".to_owned())?;
            timeout_value
                .as_i64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| "invalid timeoutlen".to_owned())
        })
        .ok_or_else(|| "configuration VM is not running".to_owned())?
}

pub(super) fn action_from_data(
    state: &Rc<RefCell<State>>,
    data: &rune_psychoscript::Data,
) -> Result<Action, String> {
    let id = action_id(data).ok_or_else(|| "expected a laztty action".to_owned())?;
    lookup_action(&state.borrow(), id)
}
