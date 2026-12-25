use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use laztty_terminal_api::{ShellEvent, UserVars};
use rune_psychoscript::{Data, ErrorKind, JsFn, Script, ScriptError, ScriptOptions, Sources, Val};

use super::{Action, Config, KeyMap, keymap::Binding, script::api::State};
use crate::session_wire::{PaneEvent, ProgramPrompt, ShellEventFilter};

mod api;
mod keys;
mod options;

const TIME_LIMIT: Duration = Duration::from_millis(100);
const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 256;

pub(crate) enum KeyResult {
    Action(Action),
    Pass,
    Consumed,
}

#[derive(Default)]
pub(crate) struct ShellHandlers(Option<Rc<RefCell<Runtime>>>);

struct Runtime {
    sources: Sources,
    loaded: Loaded,
    needs_rebuild: bool,
    resume_taken: bool,
}

struct Loaded {
    state: Rc<RefCell<State>>,
    script: Script,
    resume_callback: Option<JsFn>,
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
        let (loaded, _) = build_loaded(self.sources.clone())?;
        self.loaded = loaded;
        self.needs_rebuild = false;
        Ok(())
    }

    fn recover_after_failure(&mut self) {
        self.needs_rebuild = true;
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
        let pane = i64::try_from(pane_id).map_err(|_| {
            ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range")
        })?;
        let mut event = BTreeMap::new();
        event.insert("pane".into(), pane_data(pane, Some(user_vars)));
        let data = Data::Map(event);
        let guard = CallGuard::new(&self.loaded.state);
        let value = call_js(&self.loaded.script, &func, &data)?;
        let result = decode_key_result(&self.loaded.state, value);
        drop(guard);
        result
    }

    fn dispatch(
        &self,
        event: &PaneEvent,
        user_vars: &UserVars,
    ) -> std::result::Result<Vec<Action>, (Vec<Action>, ScriptError)> {
        let pane = i64::try_from(event.pane_id).map_err(|_| {
            (
                Vec::new(),
                ScriptError::new(ErrorKind::Runtime, "pane ID exceeds the integer range"),
            )
        })?;
        let pane = pane_data(pane, Some(user_vars));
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
        let mut actions = Vec::new();
        for (id, func) in registrations {
            let active = {
                let state = self.loaded.state.borrow();
                state
                    .events
                    .user_var_changed
                    .iter()
                    .chain(state.events.command_finished.iter())
                    .any(|registration| registration.id == id)
            };
            if !active {
                continue;
            }
            let guard = CallGuard::new(&self.loaded.state);
            let value = match call_js(&self.loaded.script, &func, &data) {
                Ok(value) => value,
                Err(error) => {
                    drop(guard);
                    return Err((actions, error));
                }
            };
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
        let value = call_js(&self.loaded.script, &func, data)?;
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
        match result {
            Ok(actions) => DispatchOutcome {
                actions,
                error: None,
            },
            Err((actions, error)) => {
                if is_fatal(&error) {
                    runtime.borrow_mut().recover_after_failure();
                }
                let context = match &event.event {
                    ShellEvent::UserVarSet { name, .. } => {
                        format!("TypeScript handler for user variable {name:?}")
                    }
                    ShellEvent::CommandFinished { .. } => {
                        "TypeScript handler for command completion".to_owned()
                    }
                };
                DispatchOutcome {
                    actions,
                    error: Some(script_error(error).context(context)),
                }
            }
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
            let runtime = runtime.borrow();
            runtime.key(index, pane_id, user_vars)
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

fn user_vars_data(user_vars: &UserVars) -> Data {
    Data::Map(
        user_vars
            .iter()
            .map(|(name, value)| (name.clone(), Data::String(value.clone())))
            .collect(),
    )
}

fn pane_data(id: i64, user_vars: Option<&UserVars>) -> Data {
    let mut pane = BTreeMap::new();
    pane.insert("id".into(), Data::Integer(id));
    let vars = user_vars
        .map(user_vars_data)
        .unwrap_or_else(|| Data::Map(BTreeMap::new()));
    pane.insert("userVars".into(), vars);
    Data::Map(pane)
}

fn is_promise(ctx: &rune_psychoscript::HostCtx<'_>, value: Val) -> bool {
    ctx.is_object(value)
        && ctx
            .obj_get_str(value, "then")
            .is_some_and(|then| ctx.is_fn(then))
}

fn call_js(script: &Script, func: &JsFn, data: &Data) -> std::result::Result<Data, ScriptError> {
    let result = script.eval_fn_with(
        func,
        |ctx| [data.to_val(ctx)],
        |ctx, value| {
            if value.is_null() {
                return Err("null is not a valid callback result".to_owned());
            }
            if is_promise(ctx, value) {
                return Err("async handlers are unsupported".to_owned());
            }
            Ok(Data::from_val(ctx, value))
        },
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

fn build_loaded(sources: Sources) -> Result<(Loaded, Config)> {
    let state = Rc::new(RefCell::new(State::new()));
    let setup_state = Rc::clone(&state);
    let options = ScriptOptions::new()
        .with_ui(false)
        .time_limit(TIME_LIMIT)
        .memory_limit(MEMORY_LIMIT)
        .on_log(|level, message| match level {
            rune_psychoscript::LogLevel::Info => {
                tracing::info!(target: "laztty::config", "{message}")
            }
            rune_psychoscript::LogLevel::Warn => {
                tracing::warn!(target: "laztty::config", "{message}")
            }
            rune_psychoscript::LogLevel::Error => {
                tracing::error!(target: "laztty::config", "{message}")
            }
        })
        .setup(move |host| api::install_module(host, Rc::clone(&setup_state)));
    let script = Script::with_options("laztty-config", sources, options);
    if let Some(error) = script.error() {
        return Err(script_error(error));
    }
    state.borrow_mut().loading = false;
    let handle = state
        .borrow()
        .keymap_handle
        .context("keymap module is missing")?;
    let timeout = api::read_keymap_options(&script, handle).map_err(|message| anyhow!(message))?;
    let (mut config, resume_callback) = {
        let mut state = state.borrow_mut();
        std::mem::take(&mut state.config).finish()
    };
    let tables = {
        let state = state.borrow();
        build_tables(&state)
    };
    config.keymap = KeyMap::compile(tables, timeout)?;
    Ok((
        Loaded {
            state,
            script,
            resume_callback,
        },
        config,
    ))
}

pub(super) fn evaluate(path: &Path, source: &str) -> Result<(Config, Vec<(PathBuf, String)>)> {
    let (sources, files) = load_sources(path, source)?;
    let rebuild_sources = sources.clone();
    let (loaded, mut config) = build_loaded(sources)?;
    if loaded.state.borrow().has_handlers() || loaded.resume_callback.is_some() {
        config.shell_handlers = ShellHandlers::new(Runtime {
            sources: rebuild_sources,
            loaded,
            needs_rebuild: false,
            resume_taken: false,
        });
    }
    Ok((config, files))
}

fn load_sources(path: &Path, source: &str) -> Result<(Sources, Vec<(PathBuf, String)>)> {
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let entry_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("configuration file name is not valid UTF-8")?
        .to_owned();
    if source.len() > MAX_FILE_BYTES {
        bail!("configuration file exceeds 1 MiB: {}", path.display());
    }
    let entry_path = std::path::absolute(path)?;
    let mut sources = Sources::new().with(&entry_name, source).entry(&entry_name);
    let mut files = vec![(entry_path, source.to_owned())];
    let mut queue = vec![(entry_name, source.to_owned())];
    let mut index = 0;
    while index < queue.len() {
        let (from_file, text) = queue[index].clone();
        index += 1;
        for spec in import_specs(&text) {
            if !(spec.starts_with("./") || spec.starts_with("../")) {
                continue;
            }
            let from_dir = parent_dir(&from_file);
            let Some(resolved) = resolve_confined(from_dir, &spec) else {
                bail!("{from_file}: import escapes configuration folder: {spec:?}");
            };
            let Some(found) = find_file(folder, &resolved) else {
                bail!("{from_file}: module not found: {spec:?}");
            };
            if sources.get(&found).is_some() {
                continue;
            }
            ensure!(
                files.len() < MAX_FILES,
                "configuration imports exceed {MAX_FILES} files"
            );
            let file_path = folder.join(&found);
            let metadata = std::fs::metadata(&file_path)
                .with_context(|| format!("read {}", file_path.display()))?;
            if metadata.len() > MAX_FILE_BYTES as u64 {
                bail!("configuration file exceeds 1 MiB: {}", file_path.display());
            }
            let imported = std::fs::read_to_string(&file_path)
                .with_context(|| format!("read {}", file_path.display()))?;
            if imported.len() > MAX_FILE_BYTES {
                bail!("configuration file exceeds 1 MiB: {}", file_path.display());
            }
            sources.insert(&found, imported.clone());
            let absolute = std::path::absolute(&file_path)?;
            files.push((absolute, imported.clone()));
            queue.push((found, imported));
        }
    }
    Ok((sources, files))
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[..index],
        None => "",
    }
}

fn resolve_confined(base_dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = base_dir
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    for segment in spec.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn is_script_path(path: &str) -> bool {
    path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".tsx")
        || (path.ends_with(".ts") && !path.ends_with(".d.ts"))
        || path.ends_with(".json")
}

fn file_exists(folder: &Path, rel: &str) -> bool {
    is_script_path(rel) && folder.join(rel).is_file()
}

fn find_file(folder: &Path, base: &str) -> Option<String> {
    if file_exists(folder, base) {
        return Some(base.to_owned());
    }
    if let Some(stem) = base.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".jsx"] {
            let candidate = format!("{stem}{ext}");
            if file_exists(folder, &candidate) {
                return Some(candidate);
            }
        }
        return None;
    }
    if let Some(stem) = base.strip_suffix(".jsx") {
        let candidate = format!("{stem}.tsx");
        return file_exists(folder, &candidate).then_some(candidate);
    }
    if base.ends_with(".ts") || base.ends_with(".tsx") || base.ends_with(".json") {
        return None;
    }
    const SUFFIXES: [&str; 13] = [
        ".js",
        ".ts",
        ".tsx",
        ".jsx",
        "/index.js",
        "/index.ts",
        "/index.tsx",
        "/index.jsx",
        "/init.js",
        "/init.ts",
        "/init.tsx",
        "/init.jsx",
        ".json",
    ];
    for suffix in SUFFIXES {
        let candidate = format!("{base}{suffix}");
        if file_exists(folder, &candidate) {
            return Some(candidate);
        }
    }
    None
}

enum ImportToken {
    Ident(String),
    Str(String),
    Punct(char),
}

fn tokenize_imports(source: &str) -> Vec<ImportToken> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
        } else if byte == b'\'' || byte == b'"' {
            let quote = byte;
            index += 1;
            let mut text = String::new();
            while index < bytes.len() && bytes[index] != quote {
                if bytes[index] == b'\\' && index + 1 < bytes.len() {
                    index += 1;
                    text.push(bytes[index] as char);
                } else {
                    let ch = source[index..].chars().next().expect("char boundary");
                    text.push(ch);
                    index += ch.len_utf8();
                    continue;
                }
                index += 1;
            }
            index = (index + 1).min(bytes.len());
            tokens.push(ImportToken::Str(text));
        } else if byte == b'`' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index += 2;
                    continue;
                }
                if bytes[index] == b'`' {
                    index += 1;
                    break;
                }
                let ch = source[index..].chars().next().expect("char boundary");
                index += ch.len_utf8();
            }
        } else if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric()
                    || bytes[index] == b'_'
                    || bytes[index] == b'$')
            {
                index += 1;
            }
            tokens.push(ImportToken::Ident(source[start..index].to_owned()));
        } else {
            tokens.push(ImportToken::Punct(byte as char));
            index += 1;
        }
    }
    tokens
}

fn import_specs(source: &str) -> Vec<String> {
    let tokens = tokenize_imports(source);
    let mut specs = Vec::new();
    for window in tokens.windows(2) {
        if let [ImportToken::Ident(keyword), ImportToken::Str(spec)] = window
            && (keyword == "from" || keyword == "import")
        {
            specs.push(spec.clone());
        }
    }
    for window in tokens.windows(4) {
        let [
            ImportToken::Ident(keyword),
            ImportToken::Punct('('),
            ImportToken::Str(spec),
            ImportToken::Punct(')'),
        ] = window
        else {
            continue;
        };
        if keyword == "require" || keyword == "import" {
            specs.push(spec.clone());
        }
    }
    specs
}

#[cfg(test)]
mod tests;
