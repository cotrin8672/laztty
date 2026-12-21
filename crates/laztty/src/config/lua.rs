use super::{Action, Config};
use crate::session_wire::{PaneEvent, ProgramPrompt, ShellEventFilter};
use anyhow::{Context, Result, ensure};
use laztty_terminal_api::{ShellEvent, UserVars};
use mlua::{Function, HookTriggers, Lua, LuaSerdeExt, Table, Value, VmState, chunk::ChunkMode};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct ShellHandlers(Option<ShellRuntime>);

struct ShellRuntime {
    handlers: Handlers,
    lua: Lua,
}

#[derive(Default)]
struct Handlers {
    user_vars: BTreeMap<String, UserVarHandler>,
    command_finished: Option<Function>,
    keys: Vec<Function>,
    resume: Option<Function>,
}

enum UserVarHandler {
    Action(Action),
    Callback(Function),
}

/// Lives only in the window opened by `session recover`, not in a session or its wire format.
pub(crate) struct ResumeReview {
    lua: Lua,
    callback: Function,
    panes: BTreeMap<u64, bool>,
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
        let call = || -> mlua::Result<bool> {
            let data = self.lua.create_table_with_capacity(0, 4)?;
            data.set("executable", image)?;
            data.set("owner", if prompt.job { "shell" } else { "root" })?;
            data.set("cwd", prompt.cwd.as_str())?;
            data.set(
                "argv",
                self.lua
                    .create_sequence_from(prompt.argv.iter().map(String::as_str))?,
            )?;
            let start = Instant::now();
            set_deadline(&self.lua, 10, "Lua resume policy timed out")?;
            let result = self.callback.call::<Value>(data);
            self.lua.remove_hook();
            Ok(start.elapsed() < Duration::from_millis(10)
                && matches!(result?, Value::String(s) if s.as_bytes().as_ref() == b"skip"))
        };
        call().unwrap_or(false)
    }
}

impl ShellHandlers {
    pub(crate) fn take_resume_review(&mut self) -> Option<ResumeReview> {
        let runtime = self.0.as_mut()?;
        Some(ResumeReview {
            callback: runtime.handlers.resume.take()?,
            lua: runtime.lua.clone(),
            panes: BTreeMap::new(),
        })
    }

    pub(crate) fn filter(&self) -> ShellEventFilter {
        self.0
            .as_ref()
            .map_or_else(ShellEventFilter::default, |runtime| ShellEventFilter {
                user_vars: runtime.handlers.user_vars.keys().cloned().collect(),
                command_finished: runtime.handlers.command_finished.is_some(),
            })
    }

    pub(crate) fn dispatch(&self, event: &PaneEvent) -> Result<Option<Action>> {
        let Some(runtime) = &self.0 else {
            return Ok(None);
        };
        let callback = match &event.event {
            ShellEvent::UserVarSet { name, .. } => match runtime.handlers.user_vars.get(name) {
                Some(UserVarHandler::Action(action)) => return Ok(Some(action.clone())),
                Some(UserVarHandler::Callback(callback)) => Some(callback),
                None => None,
            },
            ShellEvent::CommandFinished { .. } => runtime.handlers.command_finished.as_ref(),
        };
        let Some(callback) = callback else {
            return Ok(None);
        };
        runtime
            .call_event(callback, event)
            .with_context(|| match &event.event {
                ShellEvent::UserVarSet { name, .. } => {
                    format!("Lua handler for user variable {name:?}")
                }
                ShellEvent::CommandFinished { .. } => "Lua handler for command completion".into(),
            })
    }

    /// Runs the function bound to a key. `None` sends the key to the pane.
    pub(crate) fn key(
        &self,
        index: usize,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> Result<Option<Action>> {
        let runtime = self.0.as_ref().context("no Lua key function is loaded")?;
        let callback = runtime
            .handlers
            .keys
            .get(index)
            .context("unknown Lua key function")?;
        runtime
            .call_key(callback, pane_id, user_vars)
            .context("Lua key function")
    }
}

impl ShellRuntime {
    fn call_event(&self, callback: &Function, event: &PaneEvent) -> mlua::Result<Option<Action>> {
        let data = self.event(event.pane_id, 3)?;
        match &event.event {
            ShellEvent::UserVarSet { name, value } => {
                data.set("name", name.as_str())?;
                data.set("value", value.as_str())?;
            }
            ShellEvent::CommandFinished { exit_code } => data.set("exit_code", *exit_code)?,
        }
        self.call(callback, data, "Lua shell event handler timed out")
    }

    fn call_key(
        &self,
        callback: &Function,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> mlua::Result<Option<Action>> {
        let data = self.event(pane_id, 2)?;
        let vars = self.lua.create_table()?;
        for (name, value) in user_vars.iter() {
            vars.set(name.as_str(), value.as_str())?;
        }
        data.set("user_vars", vars)?;
        self.call(callback, data, "Lua key function timed out")
    }

    fn event(&self, pane_id: u64, fields: usize) -> mlua::Result<Table> {
        let pane_id = i64::try_from(pane_id)
            .map_err(|_| mlua::Error::runtime("pane ID exceeds the Lua integer range"))?;
        let data = self.lua.create_table_with_capacity(0, fields)?;
        data.set("pane_id", pane_id)?;
        Ok(data)
    }

    fn call(
        &self,
        callback: &Function,
        data: Table,
        timeout: &'static str,
    ) -> mlua::Result<Option<Action>> {
        let lua = &self.lua;
        set_deadline(lua, 10, timeout)?;
        let result = callback.call::<Value>(data);
        lua.remove_hook();
        match result? {
            Value::Nil => Ok(None),
            action => action_value(lua, action).map(Some),
        }
    }
}

/// Converts a Lua action. Key functions exist only as bound keys, never as results.
fn action_value(lua: &Lua, value: Value) -> mlua::Result<Action> {
    match lua.from_value(value)? {
        Action::KeyCallback(_) => Err(mlua::Error::runtime("expected a laztty action")),
        action => Ok(action),
    }
}

fn set_deadline(lua: &Lua, milliseconds: u64, message: &'static str) -> mlua::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(milliseconds);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_, _| {
            if Instant::now() >= deadline {
                return Err(mlua::Error::runtime(message));
            }
            Ok(VmState::Continue)
        },
    )
}

fn take_resume_filter(data: &Table) -> mlua::Result<Option<Function>> {
    let Value::Function(callback) = data.raw_get::<Value>("program_resume")? else {
        return Ok(None);
    };
    // On the server this remains ask, with no automatic-launch rule.
    data.raw_set("program_resume", "ask")?;
    Ok(Some(callback))
}

pub(super) fn evaluate(path: &Path, source: &str) -> Result<Config> {
    let lua = Lua::new();
    lua.set_memory_limit(32 * 1024 * 1024)?;
    set_deadline(&lua, 500, "Lua configuration timed out")?;

    let api: Table = lua
        .load(include_str!("api.lua"))
        .set_name("laztty API")
        .eval()?;
    let finish: Function = api.get("finish")?;
    api.set("finish", Value::Nil)?;
    let handlers = Rc::new(RefCell::new(Some(Handlers::default())));
    api.set(
        "on_user_var_set",
        lua.create_function({
            let handlers = handlers.clone();
            move |lua, (name, handler): (Value, Value)| {
                let mut handlers = handlers.borrow_mut();
                let handlers = handlers.as_mut().ok_or_else(|| {
                    mlua::Error::runtime(
                        "on_user_var_set must be called while loading the configuration",
                    )
                })?;
                let Value::String(name) = name else {
                    return Err(mlua::Error::runtime("expected a user variable name string"));
                };
                let name = name.to_str()?;
                if !laztty_terminal_api::UserVars::valid_name(name.as_ref()) {
                    return Err(mlua::Error::runtime("invalid OSC 1337 user variable name"));
                }
                let handler = match handler {
                    Value::Function(callback) => UserVarHandler::Callback(callback),
                    Value::Table(_) => UserVarHandler::Action(action_value(lua, handler)?),
                    _ => {
                        return Err(mlua::Error::runtime(
                            "expected a Lua function or laztty action",
                        ));
                    }
                };
                handlers.user_vars.insert(name.to_owned(), handler);
                Ok(())
            }
        })?,
    )?;
    api.set(
        "on_command_finished",
        lua.create_function({
            let handlers = handlers.clone();
            move |_, callback: Function| {
                let mut handlers = handlers.borrow_mut();
                let handlers = handlers.as_mut().ok_or_else(|| {
                    mlua::Error::runtime(
                        "on_command_finished must be called while loading the configuration",
                    )
                })?;
                handlers.command_finished = Some(callback);
                Ok(())
            }
        })?,
    )?;
    let env = lua.create_table()?;
    for name in [
        "assert", "error", "ipairs", "pairs", "next", "type", "tonumber", "tostring", "math",
        "string", "table", "utf8",
    ] {
        env.set(name, lua.globals().get::<Value>(name)?)?;
    }
    env.set(
        "require",
        lua.create_function(move |_, name: String| {
            if name != "laztty" {
                return Err(mlua::Error::runtime(format!(
                    "unknown configuration module {name:?}"
                )));
            }
            Ok(api.clone())
        })?,
    )?;
    let data: Table = lua
        .load(source.trim_start_matches('\u{feff}'))
        .set_mode(ChunkMode::Text)
        .set_name(format!("@{}", path.display()))
        .set_environment(env)
        .eval()?;
    let resume = take_resume_filter(&data)?;
    finish.call::<()>(&data)?;
    for field in ["keys", "default_prog"] {
        if let Some(items) = data.get::<Option<Table>>(field)? {
            let length = items.raw_len();
            let mut count = 0;
            for pair in items.pairs::<Value, Value>() {
                let (index, _) = pair?;
                ensure!(
                    matches!(index, Value::Integer(i) if i >= 1 && usize::try_from(i).is_ok_and(|i| i <= length)),
                    "{field} must be a list"
                );
                count += 1;
            }
            ensure!(count == length, "{field} must be a list without gaps");
        }
    }
    let mut keys = Vec::new();
    let mut lists = Vec::new();
    if let Some(list) = data.get::<Option<Table>>("keys")? {
        lists.push(list);
    }
    if let Some(tables) = data.get::<Option<Table>>("key_tables")? {
        for pair in tables.pairs::<Value, Value>() {
            if let (_, Value::Table(list)) = pair? {
                lists.push(list);
            }
        }
    }
    // Serde cannot carry functions, so a bound function becomes its index.
    for list in lists {
        for binding in list.sequence_values::<Value>() {
            if let Value::Table(binding) = binding?
                && let Value::Function(callback) = binding.get::<Value>("action")?
            {
                let action = lua.create_table()?;
                action.set("kind", "KeyCallback")?;
                action.set("value", keys.len())?;
                binding.set("action", action)?;
                keys.push(callback);
            }
        }
    }
    // Config and its nested settings reject unknown fields during deserialization.
    let mut cfg: Config = lua.from_value(Value::Table(data))?;
    ensure!(
        cfg.cursor_blink_rate != Some(0),
        "cursor_blink_rate must be positive"
    );
    for binding in cfg.keys.iter().chain(cfg.key_tables.values().flatten()) {
        super::key_chords(&binding.key, &binding.mods)?;
        if let Action::KeyCallback(index) = binding.action {
            ensure!(index < keys.len(), "unknown action kind KeyCallback");
        }
    }
    let mut handlers = handlers.borrow_mut().take().unwrap();
    handlers.keys = keys;
    handlers.resume = resume;
    if !handlers.user_vars.is_empty()
        || handlers.command_finished.is_some()
        || !handlers.keys.is_empty()
        || handlers.resume.is_some()
    {
        lua.remove_hook();
        cfg.shell_handlers = ShellHandlers(Some(ShellRuntime { handlers, lua }));
    }
    Ok(cfg)
}
